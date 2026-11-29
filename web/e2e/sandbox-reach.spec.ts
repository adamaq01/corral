import type { Page } from '@playwright/test';
import type {
	Port,
	Reach,
	ReachOffer,
	ReachRequest,
	Sandbox,
	SandboxStatus
} from '../src/lib/api/generated/index.js';
import { expect, test } from './fixtures';

test.use({ role: 'member' });

const tcp = (number: number): Port => ({ number, protocol: 'tcp' });
const udp = (number: number): Port => ({ number, protocol: 'udp' });

const anyPort: ReachOffer = { offered: true, ports: 'any' };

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
		exposures: { ports: [], privateAddress: null },
		...status
	};
}

type Sent = { method: string; body: ReachRequest | null };

/**
 * Opens main's page with Corral answering `shown` for it and offering `offer`. Each change of its
 * reach is kept and answered with what `answer` last set, which the page then shows.
 */
async function open(page: Page, shown: Sandbox, offer: ReachOffer = anyPort) {
	let current = shown;
	let next = shown;
	const sent: Sent[] = [];
	await page.route('**/api/catalog', async (route) => {
		const response = await route.fetch();
		await route.fulfill({ response, json: { ...(await response.json()), reach: offer } });
	});
	await page.route('**/api/sandboxes/main', (route) => route.fulfill({ json: current }));
	await page.route('**/api/sandboxes/main/setup', (route) => route.fulfill({ json: [] }));
	await page.route('**/api/setup', (route) => route.fulfill({ json: [] }));
	await page.route('**/api/sandboxes/main/reach', (route) => {
		sent.push({ method: route.request().method(), body: route.request().postDataJSON() });
		current = next;
		return route.fulfill({ json: current });
	});
	await page.goto('/sandboxes/main');
	const card = page
		.locator('[data-slot="card"]')
		.filter({ has: page.locator('[data-slot="card-title"]', { hasText: /^Reach$/ }) });
	await expect(page.getByRole('heading', { level: 1, name: 'main' })).toBeVisible();
	return {
		card,
		sent,
		answer: (sandbox: Sandbox) => (next = sandbox),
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
		{ offered: true, ports: [tcp(8080), udp(53)] }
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
		offered: false,
		ports: 'any'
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
