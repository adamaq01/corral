import { randomBytes } from 'node:crypto';
import { request, type Page, type Route } from '@playwright/test';
import { expect, session, signIn, test } from './fixtures';

/** Holds the requests to `path` until `release` is called, then lets them reach Corral. */
async function hold(page: Page, path: string) {
	let release = () => {};
	const released = new Promise<void>((done) => (release = done));
	await page.route(`**${path}`, async (route: Route) => {
		await released;
		await route.fulfill({ response: await route.fetch() });
	});
	return release;
}

/** Holds the answers to requests to `path`, which Corral handles at once, until `release`. */
async function holdAnswers(page: Page, path: string) {
	let release = () => {};
	const released = new Promise<void>((done) => (release = done));
	await page.route(`**${path}`, async (route: Route) => {
		const response = await route.fetch();
		await released;
		await route.fulfill({ response });
	});
	return release;
}

test('the sandbox page and the list keep up with a power action while it runs and after', async ({
	page,
	baseURL
}) => {
	test.setTimeout(240_000);
	const member = { username: 'erin', password: randomBytes(18).toString('base64') };
	const admin = await request.newContext({ baseURL, storageState: session('admin') });
	const created = await admin.post('/auth/local/accounts', { data: { ...member, role: 'member' } });
	expect(created.ok(), await created.text()).toBe(true);
	await admin.dispose();

	await page.goto('/sign-in');
	await signIn(page, member);
	await expect(page).toHaveURL('/sandboxes');
	const sandbox = await page.request.post('/api/sandboxes', { data: { name: 'main' } });
	expect(sandbox.status(), await sandbox.text()).toBe(201);

	const badge = (scope: Page | ReturnType<Page['getByRole']>, state: string) =>
		scope.getByText(state, { exact: true });

	await test.step('the sandbox page has no Sleep card and shows a sleep done before its answer arrives', async () => {
		await page.goto('/sandboxes/main');
		await expect(badge(page, 'Running')).toBeVisible({ timeout: 90_000 });
		await expect(page.locator('[data-slot="card-title"]', { hasText: /^Sleep$/ })).toHaveCount(0);
		await expect(
			page.getByText(
				'A sandbox runs until you put it to sleep or delete it; connecting wakes a sleeping one.'
			)
		).toBeVisible();
		const release = await holdAnswers(page, '/api/sandboxes/main/stop');
		await page.getByRole('button', { name: 'Sleep' }).click();
		await expect(page.getByRole('button', { name: 'Going to sleep…' })).toBeVisible();
		await expect(page.getByRole('button', { name: 'Delete sandbox' })).toBeDisabled();
		await expect(badge(page, 'Sleeping')).toBeVisible({ timeout: 60_000 });
		const wake = page.getByRole('button', { name: 'Wake' });
		await expect(wake).toBeDisabled();
		release();
		await expect(wake).toBeEnabled();
	});

	await test.step('the list, opened while a wake is in flight, follows it to running', async () => {
		const release = await hold(page, '/api/sandboxes/main/wake');
		await page.getByRole('button', { name: 'Wake' }).click();
		await expect(page.getByRole('button', { name: 'Waking…' })).toBeVisible();
		await expect(page.getByText('Starting main. This usually takes under a minute.')).toBeVisible();
		await expect(page.getByRole('button', { name: 'Make default' })).toHaveCount(0);
		await page
			.getByRole('navigation', { name: 'Main' })
			.getByRole('link', { name: 'Sandboxes' })
			.click();
		const row = page.getByRole('list', { name: 'Sandboxes' }).getByRole('listitem');
		await expect(badge(row, 'Sleeping')).toBeVisible();
		release();
		await expect(badge(row, 'Running')).toBeVisible({ timeout: 90_000 });
	});

	await test.step('a setup change marks the running sandbox until a restart', async () => {
		const created = await page.request.post('/api/setup', {
			data: {
				kind: 'variable',
				target: 'LIFECYCLE_TOKEN',
				secret: true,
				template: false,
				applyToNew: false,
				value: { text: 'one' }
			}
		});
		expect(created.ok(), await created.text()).toBe(true);
		const { id } = await created.json();
		const attached = await page.request.put(`/api/sandboxes/main/setup/${id}`, {
			headers: { 'Content-Type': 'application/json' }
		});
		expect(attached.ok(), await attached.text()).toBe(true);
		await page.goto('/sandboxes/main');
		const stale = page.getByRole('alert').filter({ hasText: 'Restart to apply your changes' });
		await expect(stale).toContainText('Your setup changed after this sandbox started.');

		await page
			.getByRole('navigation', { name: 'Main' })
			.getByRole('link', { name: 'Sandboxes' })
			.click();
		const row = page.getByRole('list', { name: 'Sandboxes' }).getByRole('listitem');
		await expect(row).toContainText('Restart to apply your setup changes.');
		await row.getByRole('button', { name: 'Restart main' }).click();
		await expect(row).not.toContainText('Restart to apply', { timeout: 90_000 });
		await expect(badge(row, 'Running')).toBeVisible({ timeout: 90_000 });

		await page.goto('/sandboxes/main');
		await expect(badge(page, 'Running')).toBeVisible();
		await expect(stale).toHaveCount(0);
	});

	const deleted = await page.request.delete('/api/me');
	expect(deleted.ok(), await deleted.text()).toBe(true);
});

test('a sandbox made with reach waits on its address, and reach past the allowance is refused', async ({
	page,
	baseURL
}) => {
	test.setTimeout(240_000);
	const member = { username: 'rhea', password: randomBytes(18).toString('base64') };
	const admin = await request.newContext({ baseURL, storageState: session('admin') });
	const created = await admin.post('/auth/local/accounts', { data: { ...member, role: 'member' } });
	expect(created.ok(), await created.text()).toBe(true);
	const offered = await admin.put('/api/admin/settings/reach', { data: { enabled: true } });
	expect(offered.ok(), await offered.text()).toBe(true);
	const port = 40_000 + (randomBytes(2).readUInt16BE() % 20_000);

	try {
		await page.goto('/sign-in');
		await signIn(page, member);
		await expect(page).toHaveURL('/sandboxes');
		const newSandbox = async (name: string, ports: string) => {
			await page.getByRole('button', { name: 'New sandbox' }).first().click();
			const dialog = page.getByRole('dialog', { name: 'New sandbox' });
			await dialog.getByLabel('Name').fill(name);
			await dialog.getByRole('switch', { name: 'Give it an address on the home network' }).click();
			await dialog.getByLabel('Ports').fill(ports);
			await dialog.getByRole('button', { name: 'Create sandbox' }).click();
			return dialog;
		};

		const answered = page.waitForResponse(
			(response) =>
				response.url().endsWith('/api/sandboxes') && response.request().method() === 'POST'
		);
		await newSandbox('web', `${port}/tcp`);
		const answer = await answered;
		expect(answer.status(), await answer.text()).toBe(201);
		const asked = { requested: [{ number: port, protocol: 'tcp' }], address: null, pending: true };
		expect((await answer.json()).reach).toMatchObject(asked);
		await expect(page).toHaveURL('/sandboxes/web');
		await expect(page.getByText('Running', { exact: true })).toBeVisible({ timeout: 90_000 });
		const web = await page.request.get('/api/sandboxes/web');
		expect((await web.json()).reach).toMatchObject(asked);

		await page.goto('/sandboxes');
		const refused = await newSandbox('api', `${port + 1}/tcp`);
		await expect(refused.getByRole('alert')).toHaveText(
			'limit reached: you already have 1 sandbox with reach, the most this Corral allows'
		);
		await expect(refused).toBeVisible();
		const names = (await (await page.request.get('/api/sandboxes')).json()).map(
			(sandbox: { name: string }) => sandbox.name
		);
		expect(names).toEqual(['web']);
	} finally {
		await admin.put('/api/admin/settings/reach', { data: {} });
		await admin.dispose();
		await page.request.delete('/api/me');
	}
});

test('reach asked for on the sandbox page waits for a restart, sleeps with it, and goes when removed', async ({
	page,
	baseURL
}) => {
	test.setTimeout(300_000);
	const member = { username: 'nell', password: randomBytes(18).toString('base64') };
	const admin = await request.newContext({ baseURL, storageState: session('admin') });
	const created = await admin.post('/auth/local/accounts', { data: { ...member, role: 'member' } });
	expect(created.ok(), await created.text()).toBe(true);
	const offered = await admin.put('/api/admin/settings/reach', { data: { enabled: true } });
	expect(offered.ok(), await offered.text()).toBe(true);
	const port = `${40_000 + (randomBytes(2).readUInt16BE() % 20_000)}/tcp`;

	try {
		await page.goto('/sign-in');
		await signIn(page, member);
		await expect(page).toHaveURL('/sandboxes');
		const sandbox = await page.request.post('/api/sandboxes', { data: { name: 'main' } });
		expect(sandbox.status(), await sandbox.text()).toBe(201);
		await page.goto('/sandboxes/main');
		await expect(page.getByText('Running', { exact: true })).toBeVisible({ timeout: 90_000 });

		const card = page
			.locator('[data-slot="card"]')
			.filter({ has: page.locator('[data-slot="card-title"]', { hasText: /^Reach$/ }) });
		const stale = page.getByRole('alert').filter({ hasText: 'Restart to apply your changes' });
		const none =
			'No address on the home network. Ask for one and the ports it listens on; it applies at the next start.';

		await test.step('asked for, the reach waits on a restart', async () => {
			await expect(card).toContainText(none);
			await card.getByRole('button', { name: 'Ask for reach' }).click();
			const dialog = page.getByRole('dialog', { name: 'Ask for reach' });
			await dialog.getByLabel('Ports').fill(port);
			await dialog.getByRole('button', { name: 'Save reach' }).click();
			await expect(dialog).toBeHidden();
			await expect(page.getByText('Saved the reach; restart to apply it')).toBeVisible();
			await expect(stale).toContainText('The reach changed after this sandbox started.');
			await expect(card).toContainText('Address pending');
			await expect(card.getByRole('list', { name: 'Ports' })).toHaveText(port);
			await expect(card).toContainText('Restart to apply the ports you changed.');
		});

		await test.step('a restart puts the ports in force', async () => {
			await page.getByRole('button', { name: 'Restart' }).click();
			await expect(page.getByRole('button', { name: 'Restarting…' })).toBeHidden({
				timeout: 90_000
			});
			await expect(page.getByText('Running', { exact: true })).toBeVisible({ timeout: 90_000 });
			await expect(stale).toHaveCount(0);
			await expect(card).not.toContainText('Restart to apply');
			await expect(card.getByRole('list', { name: 'Ports' })).toHaveText(port);
			const answer = await (await page.request.get('/api/sandboxes/main')).json();
			expect(answer.reach).toMatchObject({ requested: [answer.reach.ports[0]], stale: false });
			expect(`${answer.reach.ports[0].number}/${answer.reach.ports[0].protocol}`).toBe(port);
		});

		await test.step('asleep, it keeps the reach and says it does not answer', async () => {
			await page.getByRole('button', { name: 'Sleep' }).click();
			await expect(page.getByText('Sleeping', { exact: true })).toBeVisible({ timeout: 60_000 });
			await expect(card).toContainText('Asleep, it does not answer on this address.');
			await expect(card.getByRole('list', { name: 'Ports' })).toHaveText(port);
		});

		await test.step('removed, the reach goes at the next start', async () => {
			await card.getByRole('button', { name: 'Remove reach' }).click();
			await page.getByRole('alertdialog').getByRole('button', { name: 'Remove reach' }).click();
			await expect(
				page.getByText('Removed the reach; it goes at the next start', { exact: true })
			).toBeVisible();
			await expect(card).toContainText('You removed the reach; it goes at the next start.');
			await page.getByRole('button', { name: 'Wake' }).click();
			await expect(page.getByText('Running', { exact: true })).toBeVisible({ timeout: 90_000 });
			await expect(card).toContainText(none);
			const answer = await (await page.request.get('/api/sandboxes/main')).json();
			expect(answer.reach).toBeNull();
		});
	} finally {
		await admin.put('/api/admin/settings/reach', { data: {} });
		await admin.dispose();
		await page.request.delete('/api/me');
	}
});
