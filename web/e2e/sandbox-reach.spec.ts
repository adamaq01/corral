import type { Locator, Page } from '@playwright/test';
import type {
	AudienceChange,
	ExposeChange,
	ExposedPort,
	Port,
	PublicOffer,
	Reach,
	ReachOffer,
	ReachRequest,
	Sandbox,
	SandboxStatus,
	Share
} from '../src/lib/api/generated/index.js';
import { expect, test } from './fixtures';

test.use({ role: 'member' });

const tcp = (number: number): Port => ({ number, protocol: 'tcp' });
const udp = (number: number): Port => ({ number, protocol: 'udp' });

const anyPort: ReachOffer = { offered: true, ports: 'any' };
const noPublic: PublicOffer = { offered: false };
const publicOffer: PublicOffer = { offered: true };

function atHostname(port: Port, hostname: string, extra: Partial<ExposedPort> = {}): ExposedPort {
	return {
		port,
		kind: 'hostname',
		hostname,
		origin: 'http',
		insecure: false,
		audience: 'only-me',
		share: null,
		audiencePending: false,
		pending: false,
		removing: false,
		...extra
	};
}

function atPrivate(port: Port, extra: Partial<ExposedPort> = {}): ExposedPort {
	return {
		port,
		kind: 'private',
		hostname: null,
		origin: null,
		insecure: false,
		audience: null,
		share: null,
		audiencePending: false,
		pending: false,
		removing: false,
		...extra
	};
}

function exposing(
	status: SandboxStatus,
	ports: ExposedPort[],
	privateAddress: string | null = null
): Sandbox {
	return { ...main(status, null), exposures: { ports, privateAddress, needsRestart: false } };
}

function reach(extra: Partial<Reach> = {}): Reach {
	return {
		requested: [tcp(8080)],
		ports: [tcp(8080)],
		address: '192.168.2.241',
		pending: false,
		stale: false,
		...extra
	};
}

function main(status: SandboxStatus, reached: Reach | null, staleSetup = false): Sandbox {
	return {
		name: 'main',
		image: 'dev',
		size: 'small',
		isDefault: true,
		ssh: { username: 'main.bob', host: '127.0.0.1', port: 48291 },
		createdAt: '2026-11-02T09:30:00Z',
		staleSetup,
		deleteAt: null,
		repository: null,
		reach: reached,
		exposures: { ports: [], privateAddress: null, needsRestart: false },
		...status
	};
}

type Sent = { method: string; body: ReachRequest | null };

type Exposed = { method: string; path: string; body: ExposeChange | AudienceChange | null };

type Offers = {
	reach?: ReachOffer;
	public?: PublicOffer;
	/** The signed-in member's email address, which "Only me" needs. */
	email?: string | null;
};

/**
 * Opens main's page with Corral answering `shown` for it and offering `offers`. Each change of its
 * reach or its exposures is kept and answered with what `answer` last set, which the page then
 * shows, or with the failure set with it, as when Corral stores a change it then fails to apply.
 */
async function open(
	page: Page,
	shown: Sandbox,
	{ reach = anyPort, public: offered = noPublic, email = 'bob@example.lan' }: Offers = {}
) {
	let current = shown;
	let next = shown;
	let failure: string | null = null;
	const sent: Sent[] = [];
	const exposed: Exposed[] = [];
	await page.route('**/api/catalog', async (route) => {
		const response = await route.fetch();
		const json = { ...(await response.json()), reach, public: offered };
		await route.fulfill({ response, json });
	});
	await page.route('**/api/me', async (route) => {
		const response = await route.fetch();
		await route.fulfill({ response, json: { ...(await response.json()), email } });
	});
	await page.route('**/api/sandboxes/main', (route) => route.fulfill({ json: current }));
	await page.route('**/api/sandboxes/main/setup', (route) => route.fulfill({ json: [] }));
	await page.route('**/api/setup', (route) => route.fulfill({ json: [] }));
	await page.route('**/api/sandboxes/main/reach', (route) => {
		sent.push({ method: route.request().method(), body: route.request().postDataJSON() });
		current = next;
		return route.fulfill({ json: current });
	});
	await page.route(/\/api\/sandboxes\/main\/exposures(\/[^/]+(\/audience)?)?$/, (route) => {
		const request = route.request();
		const path = new URL(request.url()).pathname;
		exposed.push({ method: request.method(), path, body: request.postDataJSON() });
		current = next;
		return failure
			? route.fulfill({ status: 500, json: { error: failure } })
			: route.fulfill({ json: current });
	});
	await page.goto('/sandboxes/main');
	const card = page
		.locator('[data-slot="card"]')
		.filter({ has: page.locator('[data-slot="card-title"]', { hasText: /^Reach$/ }) });
	await expect(page.getByRole('heading', { level: 1, name: 'main' })).toBeVisible();
	return {
		card,
		sent,
		exposed,
		answer: (sandbox: Sandbox, failed: string | null = null) => {
			next = sandbox;
			failure = failed;
		},
		show: async (sandbox: Sandbox) => {
			current = next = sandbox;
			await page.reload();
		}
	};
}

const toast = (page: Page) => page.locator('[data-sonner-toast]');
const staleAlert = (page: Page) =>
	page.getByRole('alert').filter({ hasText: 'Restart to apply your changes' });

test('with no reach, the card asks for one, and the ports are typed to the rule and saved', async ({
	page
}) => {
	const { card, sent, answer } = await open(page, main({ state: 'running' }, null));
	await expect(card).toContainText(
		'No address on the home network. Ask for one and the ports it listens on; it applies at the next start.'
	);
	await expect(staleAlert(page)).toHaveCount(0);

	await card.getByRole('button', { name: 'Ask for reach' }).click();
	const dialog = page.getByRole('dialog', { name: 'Ask for reach' });
	const ports = dialog.getByLabel('Ports');
	const save = dialog.getByRole('button', { name: 'Save reach' });
	const rule = 'Up to 16 ports, each as number/tcp or number/udp, not 22.';
	await expect(ports).toHaveAttribute('placeholder', '8080/tcp 9000/udp');
	await expect(dialog.getByText(rule)).toBeVisible();
	await expect(save).toBeDisabled();
	await ports.fill('22/tcp');
	await expect(dialog.getByRole('alert')).toHaveText(rule);
	await expect(save).toBeDisabled();

	answer(
		main(
			{ state: 'running' },
			reach({
				requested: [tcp(8080), udp(9000)],
				ports: [],
				address: null,
				pending: true,
				stale: true
			})
		)
	);
	await ports.fill('8080/tcp 9000/udp');
	await expect(dialog.getByRole('alert')).toHaveCount(0);
	await save.click();
	await expect(dialog).toBeHidden();
	expect(sent).toEqual([{ method: 'PUT', body: { ports: [tcp(8080), udp(9000)] } }]);
	await expect(toast(page)).toContainText('Saved the reach; restart to apply it');

	await expect(card).toContainText('Address pending');
	await expect(card.getByRole('list', { name: 'Ports' }).getByRole('listitem')).toHaveText([
		'8080/tcp',
		'9000/udp'
	]);
	await expect(card).toContainText('Restart to apply the ports you changed.');
	await expect(staleAlert(page)).toContainText('The reach changed after this sandbox started.');
	await expect(page.getByRole('button', { name: 'Restart' })).toBeVisible();
});

test('a reach asked for and waiting on its address shows the ports it asked for', async ({
	page
}) => {
	const { card } = await open(
		page,
		main({ state: 'running' }, reach({ address: null, pending: true }))
	);
	await expect(card).toContainText('Address pending');
	await expect(card.getByRole('list', { name: 'Ports' }).getByRole('listitem')).toHaveText([
		'8080/tcp'
	]);
	await expect(card.getByRole('button', { name: /^Copy/ })).toHaveCount(0);
	await expect(card).not.toContainText('Restart to apply');
	await expect(card.getByRole('button', { name: 'Change ports' })).toBeVisible();
	await expect(card.getByRole('button', { name: 'Remove reach' })).toBeVisible();
	await expect(staleAlert(page)).toHaveCount(0);
});

test('a reached sandbox shows its address to copy and its ports', async ({ page }) => {
	const { card } = await open(
		page,
		main(
			{ state: 'running' },
			reach({ requested: [tcp(8080), udp(9000)], ports: [udp(9000), tcp(8080)] })
		)
	);
	await expect(card.getByRole('figure')).toContainText('192.168.2.241');
	await expect(card.getByRole('button', { name: 'Copy Address' })).toBeVisible();
	await expect(card).not.toContainText('Address pending');
	await expect(card.getByRole('list', { name: 'Ports' }).getByRole('listitem')).toHaveText([
		'9000/udp',
		'8080/tcp'
	]);
	await expect(card).not.toContainText('Asleep');
	await expect(card).not.toContainText('Restart to apply');
});

test('a reach changed since the start says a restart applies it, alongside the setup', async ({
	page
}) => {
	const { card } = await open(
		page,
		main(
			{ state: 'running' },
			reach({ requested: [tcp(8080), udp(9000)], ports: [tcp(8080)], stale: true }),
			true
		)
	);
	await expect(card).toContainText('Restart to apply the ports you changed.');
	await expect(card.getByRole('list', { name: 'Ports' }).getByRole('listitem')).toHaveText([
		'8080/tcp'
	]);
	await expect(staleAlert(page)).toContainText(
		'Your setup and the reach changed after this sandbox started.'
	);

	await card.getByRole('button', { name: 'Change ports' }).click();
	const dialog = page.getByRole('dialog', { name: 'Change ports' });
	await expect(dialog.getByLabel('Ports')).toHaveValue('8080/tcp 9000/udp');
});

test('a reach removed while running holds until the restart', async ({ page }) => {
	const { card } = await open(
		page,
		main({ state: 'running' }, reach({ requested: null, stale: true }))
	);
	await expect(card.getByRole('figure')).toContainText('192.168.2.241');
	await expect(card).toContainText('You removed the reach; it goes at the next start.');
	await expect(card).not.toContainText('Restart to apply the ports');
	await expect(card.getByRole('button', { name: 'Remove reach' })).toHaveCount(0);
	await expect(card.getByRole('button', { name: 'Change ports' })).toHaveCount(0);
	await expect(card.getByRole('button', { name: 'Ask for reach' })).toBeVisible();
	await expect(staleAlert(page)).toContainText('The reach changed after this sandbox started.');
});

test('asleep, the card says the address does not answer', async ({ page }) => {
	const { card } = await open(page, main({ state: 'sleeping' }, reach()));
	await expect(card.getByRole('figure')).toContainText('192.168.2.241');
	await expect(card).toContainText('Asleep, it does not answer on this address.');
	await expect(staleAlert(page)).toHaveCount(0);
});

test('removing the reach asks first, without a typed name, and says when it goes', async ({
	page
}) => {
	const { card, sent, answer } = await open(page, main({ state: 'running' }, reach()));
	answer(main({ state: 'running' }, reach({ requested: null, stale: true })));
	await card.getByRole('button', { name: 'Remove reach' }).click();
	const confirm = page.getByRole('alertdialog');
	await expect(confirm).toContainText('Remove the reach of main?');
	await expect(confirm.getByRole('textbox')).toHaveCount(0);
	await confirm.getByRole('button', { name: 'Remove reach' }).click();
	await expect(confirm).toBeHidden();
	expect(sent).toEqual([{ method: 'DELETE', body: null }]);
	await expect(toast(page)).toContainText('Removed the reach; it goes at the next start');
	await expect(card).toContainText('You removed the reach; it goes at the next start.');
});

test('where the admin allows only some ports, the member checks them off', async ({ page }) => {
	const { card, sent, answer } = await open(
		page,
		main({ state: 'running' }, reach({ requested: [udp(53)], ports: [udp(53)] })),
		{ reach: { offered: true, ports: [tcp(8080), udp(53)] } }
	);
	await card.getByRole('button', { name: 'Change ports' }).click();
	const dialog = page.getByRole('dialog', { name: 'Change ports' });
	const allowed = dialog.getByRole('list', { name: 'Ports' });
	await expect(allowed.getByRole('checkbox', { name: '53/udp' })).toBeChecked();
	await expect(allowed.getByRole('checkbox', { name: '8080/tcp' })).not.toBeChecked();
	await expect(dialog.getByRole('textbox')).toHaveCount(0);

	answer(main({ state: 'running' }, reach({ requested: [tcp(8080), udp(53)], stale: true })));
	await allowed.getByRole('checkbox', { name: '8080/tcp' }).click();
	await dialog.getByRole('button', { name: 'Save reach' }).click();
	await expect(dialog).toBeHidden();
	expect(sent).toEqual([{ method: 'PUT', body: { ports: [tcp(8080), udp(53)] } }]);
});

test('where Corral does not offer reach, the card is one line, and a reach in force says it goes', async ({
	page
}) => {
	const { card, show } = await open(page, main({ state: 'running' }, null), {
		reach: { offered: false, ports: 'any' }
	});
	await expect(page.getByText('Reach is not offered on this Corral.')).toBeVisible();
	await expect(card).toHaveCount(0);
	await expect(page.getByRole('button', { name: 'Ask for reach' })).toHaveCount(0);

	await show(main({ state: 'running' }, reach()));
	await expect(card).toContainText(
		'Reach is no longer offered on this Corral; the address goes at the next start.'
	);
	await expect(card.getByRole('figure')).toContainText('192.168.2.241');
	for (const action of ['Ask for reach', 'Change ports', 'Remove reach']) {
		await expect(card.getByRole('button', { name: action })).toHaveCount(0);
	}
});

test('a restart or a wake the engine refuses shows its sentence and keeps the reach waiting', async ({
	page
}) => {
	const refusal = 'port 8080/tcp is taken by sandbox main.alice';
	const { card, show } = await open(
		page,
		main({ state: 'running' }, reach({ ports: [], address: null, pending: true, stale: true }))
	);
	for (const power of ['restart', 'wake']) {
		await page.route(`**/api/sandboxes/main/${power}`, (route) =>
			route.fulfill({ status: 409, json: { error: refusal } })
		);
	}

	await page.getByRole('button', { name: 'Restart' }).click();
	await expect(toast(page)).toContainText(`Restart failed: ${refusal}`);
	await expect(staleAlert(page)).toContainText('The reach changed after this sandbox started.');
	await expect(card).toContainText('Restart to apply the ports you changed.');

	await show(main({ state: 'sleeping' }, reach({ ports: [], address: null, pending: true })));
	await page.getByRole('button', { name: 'Wake' }).click();
	await expect(toast(page).filter({ hasText: 'Wake failed' })).toContainText(
		`Wake failed: ${refusal}`
	);
	await expect(card).toContainText('Address pending');
	await expect(card).toContainText('It applies at the next start.');
});

const NOTHING_EXPOSED =
	'Nothing is exposed outside the home network. Expose a port at a public hostname, or on the private network for devices running WARP.';

const publicPart = (card: Locator) => card.getByRole('group', { name: 'Public', exact: true });
const exposeDialog = (page: Page) => page.getByRole('dialog', { name: 'Expose a port' });

test('with nothing exposed, a port is exposed at a public hostname that only its owner opens', async ({
	page
}) => {
	const { card, exposed, answer } = await open(page, main({ state: 'running' }, null), {
		reach: { offered: false, ports: 'any' },
		public: publicOffer
	});
	const part = publicPart(card);
	await expect(part).toContainText(NOTHING_EXPOSED);
	await expect(card).toContainText('Not offered on this Corral.');
	await expect(card.getByRole('button', { name: 'Ask for reach' })).toHaveCount(0);

	await part.getByRole('button', { name: 'Expose a port' }).click();
	const dialog = exposeDialog(page);
	const port = dialog.getByLabel('Port', { exact: true });
	const expose = dialog.getByRole('button', { name: 'Expose', exact: true });
	const rule = 'A port as number/tcp, not 22.';
	await expect(port).toHaveAttribute('placeholder', '8080/tcp');
	await expect(port).toHaveAccessibleDescription(rule);
	await expect(dialog.getByRole('radio', { name: 'As a public hostname' })).toBeChecked();
	await expect(dialog.getByRole('switch', { name: 'HTTPS origin' })).not.toBeChecked();
	await expect(dialog.getByRole('switch', { name: 'Its certificate is self-signed' })).toHaveCount(
		0
	);
	const onlyMe = dialog.getByRole('radio', { name: 'Only me' });
	await expect(onlyMe).toBeChecked();
	await expect(onlyMe).toHaveAccessibleDescription('You alone, signed in as bob@example.lan.');
	await expect(expose).toBeDisabled();
	await port.fill('8080/udp');
	await expect(dialog.getByRole('alert')).toHaveText(rule);
	await expect(expose).toBeDisabled();

	answer(exposing({ state: 'running' }, [atHostname(tcp(8080), 'bob.corral.example')]));
	await port.fill('8080/tcp');
	await expect(dialog.getByRole('alert')).toHaveCount(0);
	await expose.click();
	await expect(dialog).toBeHidden();
	expect(exposed).toEqual([
		{
			method: 'PUT',
			path: '/api/sandboxes/main/exposures',
			body: {
				port: tcp(8080),
				kind: 'hostname',
				origin: 'http',
				insecure: false,
				audience: 'only-me'
			}
		}
	]);
	await expect(toast(page)).toContainText('Exposed 8080/tcp at https://bob.corral.example');

	const row = part.getByRole('listitem');
	await expect(row.getByRole('link', { name: 'https://bob.corral.example' })).toHaveAttribute(
		'href',
		'https://bob.corral.example'
	);
	await expect(row.getByRole('button', { name: 'Copy https://bob.corral.example' })).toBeVisible();
	await expect(row).toContainText('8080/tcp');
	await expect(row).toContainText('Only me');
	await expect(row).not.toContainText('Being set up');
	await expect(part).toContainText('The ports it exposes outside the home network.');
});

test('an HTTPS port with a self-signed certificate is exposed to anyone, beside one for its owner', async ({
	page
}) => {
	const web = atHostname(tcp(8080), 'bob.corral.example');
	const { card, exposed, answer } = await open(page, exposing({ state: 'running' }, [web]), {
		public: publicOffer
	});
	await publicPart(card).getByRole('button', { name: 'Expose a port' }).click();
	const dialog = exposeDialog(page);
	await dialog.getByLabel('Port', { exact: true }).fill('8443/tcp');
	await dialog.getByRole('switch', { name: 'HTTPS origin' }).click();
	await dialog.getByRole('switch', { name: 'Its certificate is self-signed' }).click();
	await dialog.getByRole('radio', { name: 'Anyone' }).click();
	const secure = atHostname(tcp(8443), 'k3x9-bob.corral.example', {
		origin: 'https',
		insecure: true,
		audience: 'anyone'
	});
	answer(exposing({ state: 'running' }, [web, secure]));
	await dialog.getByRole('button', { name: 'Expose', exact: true }).click();
	await expect(dialog).toBeHidden();
	expect(exposed.map(({ body }) => body)).toEqual([
		{ port: tcp(8443), kind: 'hostname', origin: 'https', insecure: true, audience: 'anyone' }
	]);
	await expect(toast(page)).toContainText('Exposed 8443/tcp at https://k3x9-bob.corral.example');

	const rows = publicPart(card).getByRole('listitem');
	await expect(rows).toHaveCount(2);
	await expect(rows.nth(0)).toContainText('https://bob.corral.example');
	await expect(rows.nth(0)).toContainText('Only me');
	await expect(rows.nth(1)).toContainText('https://k3x9-bob.corral.example');
	await expect(rows.nth(1)).toContainText('Anyone');
});

test('a port on the private network answers at the private address, through WARP', async ({
	page
}) => {
	const { card, exposed, answer } = await open(page, main({ state: 'running' }, null), {
		public: publicOffer
	});
	await publicPart(card).getByRole('button', { name: 'Expose a port' }).click();
	const dialog = exposeDialog(page);
	const port = dialog.getByLabel('Port', { exact: true });
	await dialog.getByRole('radio', { name: 'On the private network' }).click();
	await expect(port).toHaveAccessibleDescription('A port as number/tcp or number/udp, not 22.');
	await expect(dialog.getByRole('switch', { name: 'HTTPS origin' })).toHaveCount(0);
	await expect(dialog.getByRole('radio', { name: 'Only me' })).toHaveCount(0);
	await port.fill('53/udp');
	answer(exposing({ state: 'running' }, [atPrivate(udp(53))], '100.64.0.1'));
	await dialog.getByRole('button', { name: 'Expose', exact: true }).click();
	await expect(dialog).toBeHidden();
	expect(exposed.map(({ body }) => body)).toEqual([{ port: udp(53), kind: 'private' }]);
	await expect(toast(page)).toContainText('Exposed 53/udp at 100.64.0.1:53, through WARP');

	const row = publicPart(card).getByRole('listitem');
	await expect(row).toContainText('100.64.0.1:53');
	await expect(row).toContainText('53/udp');
	await expect(row).toContainText('Through WARP');
	await expect(row.getByRole('button', { name: 'Copy 100.64.0.1:53' })).toBeVisible();
	await expect(row.getByRole('link')).toHaveCount(0);
	await expect(publicPart(card).getByRole('link', { name: 'Set up WARP' })).toHaveAttribute(
		'href',
		/^https:\/\/developers\.cloudflare\.com\//
	);
});

test("Corral's refusal shows its sentence in the dialog, which stays open", async ({ page }) => {
	const { card } = await open(page, main({ state: 'running' }, null), { public: publicOffer });
	const refusal = 'limit reached: you already expose 4 ports, the most this Corral allows';
	await page.route('**/api/sandboxes/main/exposures', (route) =>
		route.fulfill({ status: 422, json: { error: refusal } })
	);
	await publicPart(card).getByRole('button', { name: 'Expose a port' }).click();
	const dialog = exposeDialog(page);
	await dialog.getByLabel('Port', { exact: true }).fill('3000/tcp');
	await dialog.getByRole('button', { name: 'Expose', exact: true }).click();
	await expect(dialog.getByRole('alert')).toHaveText(refusal);
	await expect(dialog).toBeVisible();
	await expect(toast(page)).toHaveCount(0);
});

test('a hostname being set up says so, and asleep the sandbox does not answer at its names', async ({
	page
}) => {
	const { card, show } = await open(
		page,
		exposing({ state: 'running' }, [
			atHostname(tcp(8080), 'bob.corral.example', { pending: true })
		]),
		{ public: publicOffer }
	);
	const row = publicPart(card).getByRole('listitem');
	await expect(row).toContainText('Being set up');
	await expect(row.getByRole('button', { name: 'Unexpose 8080/tcp' })).toBeVisible();
	await expect(card).not.toContainText('Asleep');

	await show(exposing({ state: 'sleeping' }, [atHostname(tcp(8080), 'bob.corral.example')]));
	await expect(publicPart(card)).toContainText('Asleep, it does not answer at these names.');
	await expect(row).not.toContainText('Being set up');
});

test('a port being removed says so, apart from one being set up', async ({ page }) => {
	const { card } = await open(
		page,
		exposing({ state: 'running' }, [
			atHostname(tcp(8080), 'bob.corral.example', { pending: true, removing: true }),
			atHostname(tcp(3000), 'k3x9-bob.corral.example', { pending: true })
		]),
		{ public: publicOffer }
	);
	const rows = publicPart(card).getByRole('listitem');
	await expect(rows.nth(0)).toContainText('Being removed');
	await expect(rows.nth(0)).not.toContainText('Being set up');
	await expect(rows.nth(1)).toContainText('Being set up');
	await expect(rows.nth(1)).not.toContainText('Being removed');
});

test('a sandbox started before public reach was turned on says a restart applies it', async ({
	page
}) => {
	const web = [atHostname(tcp(8080), 'bob.corral.example')];
	const started = exposing({ state: 'running' }, web);
	const before = { ...started, exposures: { ...started.exposures, needsRestart: true } };
	const { card, show } = await open(page, before, { public: publicOffer });
	const part = publicPart(card);
	await expect(part).toContainText('Restart to apply');
	await expect(part).toContainText(
		'This sandbox started before public reach was turned on. Restart it, and what you expose answers.'
	);
	await expect(staleAlert(page)).toContainText('Public reach changed after this sandbox started.');
	await expect(page.getByRole('button', { name: 'Restart' })).toBeVisible();

	await show({ ...before, staleSetup: true });
	await expect(staleAlert(page)).toContainText(
		'Your setup and public reach changed after this sandbox started.'
	);

	await show(started);
	await expect(part).not.toContainText('Restart to apply');
	await expect(staleAlert(page)).toHaveCount(0);
});

test('the list says a restart applies public reach to a sandbox started before it was on', async ({
	page
}) => {
	const started = exposing({ state: 'running' }, [atHostname(tcp(8080), 'bob.corral.example')]);
	const before = { ...started, exposures: { ...started.exposures, needsRestart: true } };
	const docs = { ...started, name: 'docs', isDefault: false };
	await page.route('**/api/sandboxes', (route) => route.fulfill({ json: [before, docs] }));
	await page.goto('/sandboxes');
	const rows = page.getByRole('list', { name: 'Sandboxes' }).getByRole('listitem');
	await expect(rows.nth(0)).toContainText('Restart to apply your changes.');
	await expect(rows.nth(0).getByRole('button', { name: 'Restart main' })).toBeVisible();
	await expect(rows.nth(1)).toContainText('docs');
	await expect(rows.nth(1)).not.toContainText('Restart to apply');
});

test('unexposing asks first, without a typed name, and the port goes', async ({ page }) => {
	const database = atPrivate(tcp(5432));
	const { card, exposed, answer } = await open(
		page,
		exposing(
			{ state: 'running' },
			[database, atHostname(tcp(8080), 'bob.corral.example')],
			'100.64.0.1'
		),
		{ public: publicOffer }
	);
	answer(exposing({ state: 'running' }, [database], '100.64.0.1'));
	await publicPart(card).getByRole('button', { name: 'Unexpose 8080/tcp' }).click();
	const confirm = page.getByRole('alertdialog');
	await expect(confirm).toContainText('Unexpose 8080/tcp?');
	await expect(confirm).toContainText('8080/tcp no longer answers at https://bob.corral.example.');
	await expect(confirm.getByRole('textbox')).toHaveCount(0);
	await confirm.getByRole('button', { name: 'Unexpose' }).click();
	await expect(confirm).toBeHidden();
	expect(exposed).toEqual([
		{ method: 'DELETE', path: '/api/sandboxes/main/exposures/8080-tcp', body: null }
	]);
	await expect(toast(page)).toContainText('Unexposed 8080/tcp');
	await expect(publicPart(card).getByRole('listitem')).toHaveCount(1);
	await expect(publicPart(card).getByRole('listitem')).toContainText('100.64.0.1:5432');
});

test('a member with no email address is told "Only me" and People need one, and may choose Anyone', async ({
	page
}) => {
	const { card, show } = await open(page, main({ state: 'running' }, null), {
		public: publicOffer,
		email: null
	});
	await publicPart(card).getByRole('button', { name: 'Expose a port' }).click();
	const dialog = exposeDialog(page);
	const expose = dialog.getByRole('button', { name: 'Expose', exact: true });
	const none = 'Needs an email address on your account; this one has none.';
	await dialog.getByLabel('Port', { exact: true }).fill('8080/tcp');
	const onlyMe = dialog.getByRole('radio', { name: 'Only me' });
	await expect(onlyMe).toBeChecked();
	await expect(onlyMe).toHaveAccessibleDescription(none);
	await expect(expose).toBeDisabled();
	const people = dialog.getByRole('radio', { name: 'People', exact: true });
	await expect(people).toHaveAccessibleDescription(none);
	await people.click();
	await dialog.getByLabel('Email addresses').fill('ada@example.com');
	await expect(expose).toBeDisabled();
	await dialog.getByRole('radio', { name: 'Anyone' }).click();
	await expect(expose).toBeEnabled();

	await show(
		exposing({ state: 'running' }, [
			atHostname(tcp(8080), 'bob.corral.example', { audience: 'anyone' })
		])
	);
	await audienceOf(card, '8080/tcp').click();
	const menu = page.getByRole('menu');
	await expect(menu.getByRole('menuitemradio', { name: 'Anyone' })).toBeChecked();
	await expect(menu.getByRole('menuitemradio', { name: 'Only me' })).toBeDisabled();
	await expect(menu.getByRole('menuitemradio', { name: 'People…' })).toBeDisabled();
	await expect(menu).toContainText(
		'Only me and People need an email address on your account; this one has none.'
	);
});

const EMAILS_RULE = 'Up to 32, one per line, each a name, one @ and a domain, without spaces.';
const GROUPS_RULE =
	'Up to 32, one per line, each a group where people sign in, up to 128 characters.';
const MEMBERS_RULE = "Up to 32, one per line, each a Corral member's name: a to z, 0 to 9 and -.";

/** The button on a hostname's row that names who may open it and changes that. */
const audienceOf = (card: Locator, label: string) =>
	publicPart(card)
		.getByRole('listitem')
		.filter({ hasText: label })
		.getByRole('button', { name: `Who may open ${label}:` });

const shareDialog = (page: Page) => page.getByRole('dialog', { name: 'Share 8080/tcp' });

test('a hostname changes who may open it from its row, and each change says so', async ({
	page
}) => {
	const web = atHostname(tcp(8080), 'bob.corral.example');
	const { card, exposed, answer } = await open(page, exposing({ state: 'running' }, [web]), {
		public: publicOffer
	});
	const audience = audienceOf(card, '8080/tcp');
	await expect(audience).toHaveAccessibleName('Who may open 8080/tcp: Only me');
	await audience.click();
	const menu = page.getByRole('menu');
	await expect(menu.getByRole('menuitemradio')).toHaveText(['Only me', 'People…', 'Anyone']);
	await expect(menu.getByRole('menuitemradio', { name: 'Only me' })).toBeChecked();
	await expect(menu).not.toContainText('email address');
	await page.keyboard.press('Escape');
	await expect(menu).toBeHidden();

	for (const [choice, value, confirmed] of [
		['Anyone', 'anyone', '8080/tcp is now open to anyone'],
		['Only me', 'only-me', '8080/tcp is now open to you'],
		['Only me', 'only-me', null],
		['Anyone', 'anyone', '8080/tcp is now open to anyone']
	] as const) {
		answer(exposing({ state: 'running' }, [{ ...web, audience: value }]));
		await audience.click();
		await page.getByRole('menuitemradio', { name: choice }).click();
		await expect(menu).toBeHidden();
		if (confirmed) {
			await expect(toast(page).first()).toContainText(confirmed);
		}
		await expect(audience).toHaveAccessibleName(`Who may open 8080/tcp: ${choice}`);
	}
	const path = '/api/sandboxes/main/exposures/8080-tcp/audience';
	expect(exposed).toEqual(
		(['anyone', 'only-me', 'anyone'] as const).map((audience) => ({
			method: 'PUT',
			path,
			body: { audience }
		}))
	);
});

test('People… shares a hostname with the addresses, groups and members named, each to its rule', async ({
	page
}) => {
	const web = atHostname(tcp(8080), 'bob.corral.example');
	const { card, exposed, answer } = await open(page, exposing({ state: 'running' }, [web]), {
		public: publicOffer
	});
	const audience = audienceOf(card, '8080/tcp');
	await audience.click();
	await page.getByRole('menuitemradio', { name: 'People…' }).click();
	const dialog = shareDialog(page);
	await expect(dialog).toContainText(
		'The people you name open https://bob.corral.example after signing in.'
	);
	await expect(dialog).toContainText(
		'You can always open it, as bob@example.lan. Share it with at least one address, group or member.'
	);
	const emails = dialog.getByLabel('Email addresses');
	const groups = dialog.getByLabel('Groups');
	const members = dialog.getByLabel('Members');
	const share = dialog.getByRole('button', { name: 'Share', exact: true });
	await expect(emails).toHaveAccessibleDescription(EMAILS_RULE);
	await expect(groups).toHaveAccessibleDescription(GROUPS_RULE);
	await expect(members).toHaveAccessibleDescription(MEMBERS_RULE);
	await expect(share).toBeDisabled();

	const many = Array.from({ length: 33 }, (_, n) => `p${n}@example.com`).join('\n');
	for (const [field, text, rule] of [
		[emails, 'ada', EMAILS_RULE],
		[emails, 'ada@example.com grace@example.com', EMAILS_RULE],
		[emails, many, EMAILS_RULE],
		[groups, 'g'.repeat(129), GROUPS_RULE],
		[members, 'Eve', MEMBERS_RULE]
	] as const) {
		await field.fill(text);
		await expect(dialog.getByRole('alert')).toHaveText(rule);
		await expect(share).toBeDisabled();
		await field.fill('');
	}
	await expect(dialog.getByRole('alert')).toHaveCount(0);
	expect(exposed).toEqual([]);

	const shared: Share = { emails: ['ada@example.com'], groups: ['family'], members: ['eve'] };
	answer(exposing({ state: 'running' }, [{ ...web, audience: 'people', share: shared }]));
	await emails.fill('ada@example.com\n\n  ada@example.com ');
	await groups.fill('family');
	await members.fill('eve');
	await share.click();
	await expect(dialog).toBeHidden();
	expect(exposed).toEqual([
		{
			method: 'PUT',
			path: '/api/sandboxes/main/exposures/8080-tcp/audience',
			body: { audience: 'people', share: shared }
		}
	]);
	await expect(toast(page)).toContainText('8080/tcp is now open to the people you named');
	await expect(audience).toHaveAccessibleName('Who may open 8080/tcp: People (3)');

	await audience.click();
	const again = page.getByRole('menuitemradio', { name: 'People…' });
	await expect(again).toBeChecked();
	await again.click();
	await expect(emails).toHaveValue('ada@example.com');
	await expect(groups).toHaveValue('family');
	await expect(members).toHaveValue('eve');
	await expect(share).toBeEnabled();
});

test("Corral's refusal of a change shows beside its row, and of a share in the dialog", async ({
	page
}) => {
	const web = atHostname(tcp(8080), 'bob.corral.example');
	const { card } = await open(page, exposing({ state: 'running' }, [web]), {
		public: publicOffer
	});
	const refusals = [
		{ status: 404, error: 'not found: exposed port 8080/tcp' },
		{
			status: 400,
			error: 'invalid: [tunnel] access.allowed_identity_providers is needed for groups'
		}
	];
	let refusal = refusals[0];
	await page.route('**/api/sandboxes/main/exposures/8080-tcp/audience', (route) =>
		route.fulfill({ status: refusal.status, json: { error: refusal.error } })
	);
	const row = publicPart(card).getByRole('listitem');
	const audience = audienceOf(card, '8080/tcp');
	await audience.click();
	await page.getByRole('menuitemradio', { name: 'Anyone' }).click();
	await expect(row.getByRole('alert')).toHaveText(refusal.error);
	await expect(audience).toHaveAccessibleName('Who may open 8080/tcp: Only me');
	await expect(toast(page)).toHaveCount(0);

	refusal = refusals[1];
	await audience.click();
	await page.getByRole('menuitemradio', { name: 'People…' }).click();
	await expect(row.getByRole('alert')).toHaveCount(0);
	const dialog = shareDialog(page);
	await dialog.getByLabel('Groups').fill('family');
	await dialog.getByRole('button', { name: 'Share', exact: true }).click();
	await expect(dialog.getByRole('alert')).toHaveText(refusal.error);
	await expect(dialog).toBeVisible();
	await expect(toast(page)).toHaveCount(0);
});

test('a change Corral stored but has not applied yet says so on the badge, whose menu still works', async ({
	page
}) => {
	const web = atHostname(tcp(8080), 'bob.corral.example');
	const { card, exposed, answer, show } = await open(page, exposing({ state: 'running' }, [web]), {
		public: publicOffer
	});
	const row = publicPart(card).getByRole('listitem');
	const audience = audienceOf(card, '8080/tcp');
	answer(
		exposing({ state: 'running' }, [{ ...web, audience: 'anyone', audiencePending: true }]),
		'internal error'
	);
	await audience.click();
	await page.getByRole('menuitemradio', { name: 'Anyone' }).click();
	await expect(row.getByRole('alert')).toHaveText('internal error');
	await expect(audience).toHaveAccessibleName('Who may open 8080/tcp: Anyone (being updated)');
	await expect(row).toContainText('Anyone (being updated)');

	answer(exposing({ state: 'running' }, [web]));
	await audience.click();
	await expect(page.getByRole('menuitemradio', { name: 'Anyone' })).toBeChecked();
	await page.getByRole('menuitemradio', { name: 'Only me' }).click();
	await expect(toast(page)).toContainText('8080/tcp is now open to you');
	await expect(audience).toHaveAccessibleName('Who may open 8080/tcp: Only me');
	expect(exposed.map(({ body }) => body)).toEqual([
		{ audience: 'anyone' },
		{ audience: 'only-me' }
	]);

	const share: Share = { emails: ['ada@example.com'], groups: ['family'], members: ['eve'] };
	await show(
		exposing({ state: 'running' }, [{ ...web, audience: 'people', share, audiencePending: true }])
	);
	await expect(audience).toHaveAccessibleName('Who may open 8080/tcp: People (3) (being updated)');
});

test('an audience still being updated is sent again when it is picked again', async ({ page }) => {
	const web = atHostname(tcp(8080), 'bob.corral.example');
	const { card, exposed, answer, show } = await open(
		page,
		exposing({ state: 'running' }, [{ ...web, audiencePending: true }]),
		{ public: publicOffer }
	);
	const audience = audienceOf(card, '8080/tcp');
	const path = '/api/sandboxes/main/exposures/8080-tcp/audience';
	await expect(audience).toHaveAccessibleName('Who may open 8080/tcp: Only me (being updated)');

	answer(exposing({ state: 'running' }, [web]));
	await audience.click();
	await page.getByRole('menuitemradio', { name: 'Only me' }).click();
	await expect(toast(page)).toContainText('8080/tcp is now open to you');
	await expect(audience).toHaveAccessibleName('Who may open 8080/tcp: Only me');
	expect(exposed).toEqual([{ method: 'PUT', path, body: { audience: 'only-me' } }]);

	const share: Share = { emails: ['ada@example.com'], groups: ['family'], members: ['eve'] };
	const shared = { ...web, audience: 'people' as const, share };
	await show(exposing({ state: 'running' }, [{ ...shared, audiencePending: true }]));
	answer(exposing({ state: 'running' }, [shared]));
	await audience.click();
	await page.getByRole('menuitemradio', { name: 'People…' }).click();
	await shareDialog(page).getByRole('button', { name: 'Share', exact: true }).click();
	await expect(shareDialog(page)).toBeHidden();
	await expect(audience).toHaveAccessibleName('Who may open 8080/tcp: People (3)');
	expect(exposed.at(-1)).toEqual({ method: 'PUT', path, body: { audience: 'people', share } });
});

test('a new hostname is shared with People from the expose dialog', async ({ page }) => {
	const { card, exposed, answer } = await open(page, main({ state: 'running' }, null), {
		public: publicOffer
	});
	await publicPart(card).getByRole('button', { name: 'Expose a port' }).click();
	const dialog = exposeDialog(page);
	const expose = dialog.getByRole('button', { name: 'Expose', exact: true });
	const emails = dialog.getByLabel('Email addresses');
	await dialog.getByLabel('Port', { exact: true }).fill('8080/tcp');
	await expect(emails).toHaveCount(0);
	const people = dialog.getByRole('radio', { name: 'People', exact: true });
	await expect(people).toHaveAccessibleDescription(
		'You and the people you name, after signing in.'
	);
	await people.click();
	await expect(dialog).toContainText(
		'You can always open it, as bob@example.lan. Share it with at least one address, group or member.'
	);
	await expect(emails).toHaveAccessibleDescription(EMAILS_RULE);
	await expect(expose).toBeDisabled();
	await emails.fill('ada');
	await expect(dialog.getByRole('alert')).toHaveText(EMAILS_RULE);
	await expect(expose).toBeDisabled();

	const share: Share = { emails: ['ada@example.com'], groups: [], members: [] };
	answer(
		exposing({ state: 'running' }, [
			atHostname(tcp(8080), 'bob.corral.example', { audience: 'people', share })
		])
	);
	await emails.fill('ada@example.com');
	await expose.click();
	await expect(dialog).toBeHidden();
	expect(exposed.map(({ body }) => body)).toEqual([
		{
			port: tcp(8080),
			kind: 'hostname',
			origin: 'http',
			insecure: false,
			audience: 'people',
			share
		}
	]);
	await expect(toast(page)).toContainText('Exposed 8080/tcp at https://bob.corral.example');
	await expect(audienceOf(card, '8080/tcp')).toHaveAccessibleName(
		'Who may open 8080/tcp: People (1)'
	);
});

test('where Corral does not expose sandboxes, there is no Public part, and what is left can be unexposed', async ({
	page
}) => {
	const { card, show } = await open(page, main({ state: 'running' }, null));
	await expect(card).toBeVisible();
	await expect(publicPart(card)).toHaveCount(0);
	await expect(page.getByRole('button', { name: 'Expose a port' })).toHaveCount(0);

	await show(exposing({ state: 'running' }, [atHostname(tcp(8080), 'bob.corral.example')]));
	await expect(publicPart(card)).toContainText(
		'This Corral no longer exposes new ports. These stay until you unexpose them.'
	);
	await expect(publicPart(card).getByRole('button', { name: 'Unexpose 8080/tcp' })).toBeVisible();
	await expect(page.getByRole('button', { name: 'Expose a port' })).toHaveCount(0);
});
