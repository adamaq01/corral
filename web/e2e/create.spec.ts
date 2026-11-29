import type { Page } from '@playwright/test';
import type { CreateSandbox, ReachOffer, SetupEntry } from '../src/lib/api/generated/index.js';
import { expect, test } from './fixtures';

test.use({ role: 'member' });

const setAt = '2026-11-20T17:45:00Z';

function entry(id: string, target: string, extra: Partial<SetupEntry> = {}): SetupEntry {
	return {
		id,
		kind: 'variable',
		target,
		secret: false,
		template: false,
		executable: false,
		applyToNew: false,
		value: { setAt, size: 4, shown: 'text', text: 'text' },
		createdAt: setAt,
		sandboxes: [],
		references: [],
		duplicate: false,
		shared: null,
		shadows: false,
		shadowed: false,
		...extra
	};
}

/**
 * Opens the New sandbox dialog over `entries` with Corral offering `reach`, keeping each body sent
 * and sending nothing on.
 */
async function openDialog(
	page: Page,
	entries: SetupEntry[],
	reach: ReachOffer = { offered: false, ports: 'any' }
) {
	const sent: CreateSandbox[] = [];
	await page.route('**/api/setup', (route) => route.fulfill({ json: entries }));
	await page.route('**/api/catalog', async (route) => {
		const response = await route.fetch();
		await route.fulfill({ response, json: { ...(await response.json()), reach } });
	});
	await page.route('**/api/sandboxes', (route) => {
		if (route.request().method() === 'GET') {
			return route.fulfill({ json: [] });
		}
		sent.push(route.request().postDataJSON());
		return route.abort();
	});
	await page.goto('/sandboxes');
	await page.getByRole('button', { name: 'New sandbox' }).first().click();
	const dialog = page.getByRole('dialog', { name: 'New sandbox' });
	return { dialog, sent, create: dialog.getByRole('button', { name: 'Create sandbox' }) };
}

test('a sandbox name outside the rule is refused before anything is sent', async ({ page }) => {
	const { dialog, sent, create } = await openDialog(page, []);
	const name = dialog.getByLabel('Name');

	await name.fill('Walk 1');
	await expect(dialog.getByRole('alert')).toHaveText(
		'Up to 32 lowercase letters, digits and dashes.'
	);
	await expect(name).toHaveAttribute('aria-invalid', 'true');
	await expect(create).toBeDisabled();
	await name.press('Enter');
	await expect(dialog).toBeVisible();

	await name.fill('walk-1');
	await expect(dialog.getByRole('alert')).toHaveCount(0);
	await expect(dialog).toContainText('ssh -p');
	await expect(create).toBeEnabled();
	expect(sent).toEqual([]);
});

test('the dialog lists what the sandbox comes with and sends the choice and the repository', async ({
	page
}) => {
	const { dialog, sent, create } = await openDialog(page, [
		entry('gateway', 'GATEWAY_URL', { shared: 'required', applyToNew: true }),
		entry('proxy', 'TEAM_PROXY', { shared: 'offered', applyToNew: true }),
		entry('token', 'GITHUB_TOKEN', { secret: true })
	]);
	const setup = dialog.getByRole('list', { name: 'What it comes with' });
	const required = setup.getByRole('listitem').filter({ hasText: 'GATEWAY_URL' });
	await expect(required).toContainText('Required');
	await expect(required.getByRole('checkbox')).toHaveCount(0);
	await expect(setup.getByRole('checkbox')).toHaveCount(2);
	const proxy = setup.getByRole('checkbox', { name: 'TEAM_PROXY' });
	const token = setup.getByRole('checkbox', { name: 'GITHUB_TOKEN' });
	await expect(proxy).toBeChecked();
	await expect(setup.getByRole('listitem').filter({ hasText: 'TEAM_PROXY' })).toContainText(
		'Offered'
	);
	await expect(token).not.toBeChecked();
	await expect(setup.getByRole('listitem').filter({ hasText: 'GITHUB_TOKEN' })).toContainText(
		'Secret'
	);
	await expect(dialog).not.toContainText('the shared one');

	await proxy.click();
	await token.click();
	await expect(proxy).not.toBeChecked();
	await expect(token).toBeChecked();

	await dialog.getByLabel('Name').fill('walk');
	const repository = dialog.getByRole('group', { name: 'Repository' });
	await expect(repository).toContainText('Cloned into ~/<name> at the first start');
	await expect(repository.getByLabel('Branch')).toBeDisabled();
	await repository.getByLabel('Clone URL').fill('git@github.com:me/walk.git');
	await expect(repository).toContainText('Cloned into ~/walk at the first start');
	await repository.getByLabel('Branch').fill('feat/setup');
	await create.click();

	await expect.poll(() => sent).toHaveLength(1);
	expect(sent[0]).toMatchObject({
		name: 'walk',
		setup: ['token'],
		repository: { url: 'git@github.com:me/walk.git', branch: 'feat/setup' }
	});
});

test('a repository URL with a login, or a bad branch, is refused before anything is sent', async ({
	page
}) => {
	const { dialog, sent, create } = await openDialog(page, []);
	await expect(dialog.getByRole('group', { name: 'Setup' })).toContainText(
		'No variables or files yet'
	);
	const url = dialog.getByLabel('Clone URL');
	const branch = dialog.getByLabel('Branch');
	const rule = 'An https://, ssh:// or git@host:path address, with no password in it.';
	await expect(dialog.getByText(rule)).toBeVisible();
	await expect(dialog.getByRole('alert')).toHaveCount(0);

	for (const login of [
		'https://me:tok3n@github.com/me/x.git',
		'https://ghp_tok3n@github.com/me/x.git'
	]) {
		await url.fill(login);
		await expect(dialog.getByRole('alert')).toHaveText(rule);
		await expect(url).toHaveAttribute('aria-invalid', 'true');
		await expect(create).toBeDisabled();
	}
	await url.press('Enter');
	await expect(dialog).toBeVisible();
	await url.fill('ssh://git@github.com/me/x.git');
	await expect(dialog.getByRole('alert')).toHaveCount(0);

	await url.fill('https://github.com/me/x.git');
	await expect(dialog.getByRole('alert')).toHaveCount(0);
	await expect(create).toBeEnabled();

	await branch.fill('a..b');
	await expect(dialog.getByRole('alert')).toContainText('git branch name');
	await expect(branch).toHaveAttribute('aria-invalid', 'true');
	await expect(create).toBeDisabled();
	await branch.fill('main');
	await expect(dialog.getByRole('alert')).toHaveCount(0);
	await expect(create).toBeEnabled();
	expect(sent).toEqual([]);
});

test('an offered entry stays listed but unchecked, saying so, while the member’s own is checked', async ({
	page
}) => {
	const { dialog } = await openDialog(page, [
		entry('shared-editor', 'EDITOR', { shared: 'offered', applyToNew: true, shadowed: true }),
		entry('own-editor', 'EDITOR', { applyToNew: true, shadows: true })
	]);
	const rows = dialog.getByRole('list', { name: 'What it comes with' }).getByRole('listitem');
	const shared = rows.filter({ hasText: 'Offered' });
	await expect(rows.filter({ hasNotText: 'Offered' }).getByRole('checkbox')).toBeChecked();
	await expect(shared.getByRole('checkbox')).not.toBeChecked();
	await expect(shared.getByRole('checkbox')).toBeDisabled();
	await expect(shared).toContainText('Your EDITOR takes the place of the shared one.');
});

test('an offered entry stays available until the member checks their own in its place', async ({
	page
}) => {
	const { dialog, sent, create } = await openDialog(page, [
		entry('shared-token', 'TOKEN', { shared: 'offered', applyToNew: true, shadowed: true }),
		entry('shared-npmrc', '.npmrc', {
			kind: 'file',
			template: true,
			references: ['TOKEN'],
			shared: 'offered',
			applyToNew: true
		}),
		entry('own-token', 'TOKEN', {
			secret: true,
			shadows: true,
			sandboxes: [{ sandbox: 'main', overridden: false, unresolved: [] }]
		})
	]);
	const rows = dialog.getByRole('list', { name: 'What it comes with' }).getByRole('listitem');
	const tokens = rows.filter({ hasText: 'TOKEN' });
	const sharedToken = tokens.filter({ hasText: 'Offered' }).getByRole('checkbox');
	const ownToken = tokens.filter({ hasNotText: 'Offered' }).getByRole('checkbox');
	const template = rows.filter({ hasText: '.npmrc' }).getByRole('checkbox');
	const note = dialog.getByText('Your TOKEN takes the place of the shared one.');

	await expect(rows.getByRole('checkbox')).toHaveCount(3);
	await expect(ownToken).not.toBeChecked();
	await expect(sharedToken).toBeChecked();
	await expect(sharedToken).toBeEnabled();
	await expect(template).toBeChecked();
	await expect(note).toHaveCount(0);
	await dialog.getByLabel('Name').fill('walk');
	await create.click();
	await expect.poll(() => sent).toHaveLength(1);
	expect(sent[0].setup).toEqual(['shared-token', 'shared-npmrc']);

	await ownToken.click();
	await expect(ownToken).toBeChecked();
	await expect(sharedToken).not.toBeChecked();
	await expect(sharedToken).toBeDisabled();
	await expect(note).toBeVisible();
	await create.click();
	await expect.poll(() => sent).toHaveLength(2);
	expect(sent[1].setup).toEqual(['shared-npmrc', 'own-token']);

	await ownToken.click();
	await expect(sharedToken).toBeEnabled();
	await expect(sharedToken).toBeChecked();
	await expect(note).toHaveCount(0);
});

test('the Reach section shows only where Corral offers reach', async ({ page }) => {
	const { dialog } = await openDialog(page, []);
	await expect(dialog.getByRole('group', { name: 'Repository' })).toBeVisible();
	await expect(dialog.getByRole('group', { name: 'Reach' })).toHaveCount(0);
	await expect(dialog.getByRole('switch')).toHaveCount(0);
});

test('a reach on any port is typed to the rule and sent with the creation', async ({ page }) => {
	const { dialog, sent, create } = await openDialog(page, [], { offered: true, ports: 'any' });
	const reach = dialog.getByRole('group', { name: 'Reach' });
	const ask = reach.getByRole('switch', { name: 'Give it an address on the home network' });
	const rule = 'Up to 16 ports, each as number/tcp or number/udp, not 22.';
	await expect(ask).not.toBeChecked();
	await expect(reach.getByLabel('Ports')).toHaveCount(0);
	await dialog.getByLabel('Name').fill('web');

	await ask.click();
	const ports = reach.getByLabel('Ports');
	await expect(ports).toHaveAttribute('placeholder', '8080/tcp 9000/udp');
	await expect(reach.getByText(rule)).toBeVisible();
	await expect(dialog.getByRole('alert')).toHaveCount(0);
	await expect(create).toBeDisabled();
	for (const bad of ['8080', '22/tcp', '8080/sctp', '70000/udp']) {
		await ports.fill(bad);
		await expect(dialog.getByRole('alert')).toHaveText(rule);
		await expect(ports).toHaveAttribute('aria-invalid', 'true');
		await expect(create).toBeDisabled();
	}
	await ports.fill(Array.from({ length: 17 }, (_, n) => `${8001 + n}/tcp`).join(' '));
	await expect(dialog.getByRole('alert')).toHaveText(rule);

	await ports.fill('8080/tcp, 9000/udp 8080/tcp');
	await expect(dialog.getByRole('alert')).toHaveCount(0);
	await create.click();
	await expect.poll(() => sent).toHaveLength(1);
	expect(sent[0]).toMatchObject({
		name: 'web',
		reach: {
			ports: [
				{ number: 8080, protocol: 'tcp' },
				{ number: 9000, protocol: 'udp' }
			]
		}
	});

	await ask.click();
	await create.click();
	await expect.poll(() => sent).toHaveLength(2);
	expect(sent[1].reach).toBeUndefined();
});

test('where the admin allows only some ports, the member checks them off', async ({ page }) => {
	const { dialog, sent, create } = await openDialog(page, [], {
		offered: true,
		ports: [
			{ number: 8080, protocol: 'tcp' },
			{ number: 53, protocol: 'udp' }
		]
	});
	const reach = dialog.getByRole('group', { name: 'Reach' });
	await dialog.getByLabel('Name').fill('dns');
	await reach.getByRole('switch', { name: 'Give it an address on the home network' }).click();
	const allowed = reach.getByRole('list', { name: 'Ports' });
	await expect(allowed.getByRole('checkbox')).toHaveCount(2);
	await expect(allowed.getByRole('checkbox', { name: '8080/tcp' })).not.toBeChecked();
	await expect(reach.getByRole('textbox')).toHaveCount(0);
	await expect(create).toBeDisabled();

	await allowed.getByRole('checkbox', { name: '53/udp' }).click();
	await create.click();
	await expect.poll(() => sent).toHaveLength(1);
	expect(sent[0].reach).toEqual({ ports: [{ number: 53, protocol: 'udp' }] });
});
