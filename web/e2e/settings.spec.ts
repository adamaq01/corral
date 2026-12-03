import { execFileSync } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { request, type APIRequestContext, type Locator, type Page } from '@playwright/test';
import type {
	AttachedEntry,
	Catalog,
	CatalogChange,
	CatalogSettings,
	ExposeChange,
	OwnedSandbox,
	PublicSettings,
	PublicSettingsChange,
	ReachSettings,
	ReachSettingsChange,
	Sandbox,
	SetupEntry,
	SharedEntry,
	SizeSetting
} from '../src/lib/api/generated/index.js';
import {
	account,
	expect,
	freshAccount,
	networkSettled,
	previewing,
	session,
	test
} from './fixtures';
import { sshOutput } from './ssh';

type Size = Omit<SizeSetting, 'source' | 'enabled'>;

test.describe('an admin', () => {
	test.use({ role: 'admin' });

	test('shows the config entries locked, adds a size, and a member sees it offered', async ({
		page,
		baseURL
	}) => {
		const member = await request.newContext({ baseURL, storageState: session('member') });
		const offered = async () => (await catalog(member)).sizes.map((size) => size.key);

		await page.goto('/admin/settings/catalog');
		await expect(
			page.getByText(
				'What the config file sets is shown here and changed there; everything else is kept here.'
			)
		).toBeVisible();
		const images = page.getByRole('table', { name: 'Images' });
		const sizes = page.getByRole('table', { name: 'Sizes' });
		for (const locked of [
			entry(images, 'dev'),
			entry(images, 'dev-again'),
			entry(sizes, 'small'),
			entry(sizes, 'roomy')
		]) {
			await expect(locked).toContainText('Set in config');
			await expect(locked.getByRole('button')).toHaveCount(0);
			await expect(locked.getByRole('switch')).toHaveCount(0);
		}

		await addSize(page, {
			key: 'roomy-2',
			label: 'Roomy 2',
			cpuRequest: '500m',
			cpuLimit: '2',
			memoryRequest: '1Gi',
			memoryLimit: '3Gi',
			homeSize: '10Gi'
		});
		const roomy = entry(sizes, 'roomy-2');
		await expect(roomy).toContainText('Roomy 2');
		await expect(page.getByText('Unsaved changes')).toBeVisible();
		await save(page);
		await expect(page.getByText('Saved the catalog')).toBeVisible();
		await expect(page.getByText('Unsaved changes')).toBeHidden();
		expect(await offered()).toContain('roomy-2');

		await roomy.getByRole('switch', { name: 'Enable roomy-2' }).click();
		await save(page);
		await expect(page.getByText('Unsaved changes')).toBeHidden();
		await expect.poll(offered).not.toContain('roomy-2');
		await page.reload();
		await expect(roomy.getByRole('switch', { name: 'Enable roomy-2' })).not.toBeChecked();

		const sent: string[] = [];
		page.on('request', (sending) => {
			if (sending.method() !== 'GET') {
				sent.push(`${sending.method()} ${sending.url()}`);
			}
		});
		await page.getByRole('button', { name: 'Add size' }).click();
		const dialog = page.getByRole('dialog', { name: 'Add size' });
		await dialog.getByLabel('Key').fill('small');
		await expect(dialog.getByText('small is set in config')).toBeVisible();
		await expect(dialog.getByRole('button', { name: 'Add size' })).toBeDisabled();
		await dialog.getByRole('button', { name: 'Cancel' }).click();
		await expect(dialog).toBeHidden();
		expect(sent).toEqual([]);
		await member.dispose();
	});

	test('shows the built-in catalog as built in, and the first entries added replace it', async ({
		page
	}) => {
		const saved: CatalogChange[] = [];
		await page.route('**/api/admin/settings/catalog', async (route) => {
			if (route.request().method() === 'GET') {
				await route.fulfill({ json: builtin });
			} else {
				saved.push(route.request().postDataJSON());
				await route.fulfill({ status: 204 });
			}
		});
		await page.goto('/admin/settings/catalog');
		const images = page.getByRole('table', { name: 'Images' });
		const sizes = page.getByRole('table', { name: 'Sizes' });
		for (const offered of [entry(images, 'ubuntu'), entry(sizes, 'small')]) {
			await expect(offered).toContainText('Built in');
			await expect(offered).toContainText('Corral offers this until you add your own.');
			await expect(offered.getByRole('button')).toHaveCount(0);
			await expect(offered.getByRole('switch')).toHaveCount(0);
		}

		await page.getByRole('button', { name: 'Add image' }).click();
		const dialog = page.getByRole('dialog', { name: 'Add image' });
		await dialog.getByLabel('Key').fill('ubuntu');
		await dialog.getByLabel('Label').fill('Ubuntu');
		await dialog.getByLabel('Reference').fill('docker.io/library/ubuntu:24.04');
		await dialog.getByRole('button', { name: 'Add image' }).click();
		await expect(dialog).toBeHidden();
		const ubuntu = entry(images, 'ubuntu');
		await expect(ubuntu).toHaveCount(1);
		await expect(ubuntu).not.toContainText('Built in');
		await expect(ubuntu.getByRole('button', { name: 'Actions for ubuntu' })).toBeVisible();

		await addSize(page, {
			key: 'tiny',
			label: 'Tiny',
			cpuRequest: '250m',
			cpuLimit: '1',
			memoryRequest: '512Mi',
			memoryLimit: '1Gi',
			homeSize: '1Gi'
		});
		await expect(entry(sizes, 'small')).toHaveCount(0);
		await expect(sizes.getByRole('radio', { name: 'Default size: tiny' })).toBeChecked();
		await save(page);
		await expect.poll(() => saved.length).toBe(1);
		expect(saved[0]).toMatchObject({
			images: [{ key: 'ubuntu', reference: 'docker.io/library/ubuntu:24.04' }],
			sizes: [{ key: 'tiny' }],
			defaults: { image: 'ubuntu', size: 'tiny' }
		});
	});

	test('refuses removing a size a sandbox uses, naming it', async ({ page, baseURL }) => {
		test.setTimeout(180_000);
		const member = await newMember(page, baseURL!, 'gwen');
		await page.goto('/admin/settings/catalog');
		const sizes = page.getByRole('table', { name: 'Sizes' });
		await addSize(page, {
			key: 'snug',
			label: 'Snug',
			cpuRequest: '250m',
			cpuLimit: '1',
			memoryRequest: '512Mi',
			memoryLimit: '1Gi',
			homeSize: '1Gi'
		});
		await save(page);
		await expect(page.getByText('Saved the catalog')).toBeVisible();
		const created = await member.post('/api/sandboxes', { data: { name: 'main', size: 'snug' } });
		expect(created.status(), await created.text()).toBe(201);
		await expect
			.poll(async () => (await (await member.get('/api/sandboxes/main')).json()).state, {
				timeout: 90_000
			})
			.toBe('running');
		await networkSettled();

		const snug = entry(sizes, 'snug');
		await snug.getByRole('button', { name: 'Actions for snug' }).click();
		await page.getByRole('menuitem', { name: 'Remove' }).click();
		const confirm = page.getByRole('alertdialog', { name: 'Remove snug?' });
		const remove = confirm.getByRole('button', { name: 'Remove size' });
		await expect(remove).toBeDisabled();
		await confirm.getByLabel('Type snug to confirm').fill('snug');
		await remove.click();
		await expect(confirm).toBeHidden();
		await expect(snug).toHaveCount(0);
		await save(page);
		const refused = page.getByRole('alert').filter({ hasText: 'snug' });
		await expect(refused).toContainText('main.gwen');

		await page.getByRole('button', { name: 'Reset' }).click();
		await expect(refused).toHaveCount(0);
		await expect(snug).toContainText('Snug');
		await expect(page.getByText('Unsaved changes')).toBeHidden();

		await snug.getByRole('switch', { name: 'Enable snug' }).click();
		await save(page);
		await expect
			.poll(async () => (await catalog(member)).sizes.map((size) => size.key))
			.not.toContain('snug');
		const deleted = await member.delete('/api/me');
		expect(deleted.ok(), await deleted.text()).toBe(true);
		await member.dispose();
		await expect
			.poll(
				async () => {
					const all: OwnedSandbox[] = await (await page.request.get('/api/admin/sandboxes')).json();
					return all.filter((sandbox) => sandbox.owner.handle === 'gwen').length;
				},
				{ timeout: 60_000 }
			)
			.toBe(0);
	});

	test('lowers the limit and shows a registry whose variable is not set', async ({
		page,
		baseURL
	}) => {
		const member = await newMember(page, baseURL!, 'hana');
		const maxSandboxes = async () => (await catalog(member)).maxSandboxes;

		await page.goto('/admin/settings/limits');
		const perMember = page.getByLabel('Sandboxes per member');
		await expect(perMember).toHaveValue('5');
		await expect(page.getByLabel('Running at once')).toHaveValue('6');
		await perMember.fill('2');
		await save(page);
		await expect(page.getByText('Saved the limits')).toBeVisible();
		expect(await maxSandboxes()).toBe(2);
		await perMember.fill('5');
		await save(page);
		await expect.poll(maxSandboxes).toBe(5);

		await page.goto('/admin/settings/registries');
		await page.getByRole('button', { name: 'Add registry' }).click();
		const dialog = page.getByRole('dialog', { name: 'Add registry' });
		await dialog.getByLabel('Registry').fill('ghcr.io');
		await dialog.getByLabel('Username').fill('corral');
		await dialog.getByLabel('Password variable').fill('CORRAL_GHCR_TOKEN');
		await dialog.getByRole('button', { name: 'Add registry' }).click();
		await expect(dialog).toBeHidden();
		await save(page);
		await expect(page.getByText('Saved the registries')).toBeVisible();
		const registry = entry(page.getByRole('table', { name: 'Registries' }), 'ghcr.io');
		await expect(registry).toContainText('CORRAL_GHCR_TOKEN');
		await expect(registry).toContainText('Variable not set');

		const deleted = await member.delete('/api/me');
		expect(deleted.ok(), await deleted.text()).toBe(true);
		await member.dispose();
	});

	test('offers reach on 8080/tcp only, which a member is held to, then stops offering it', async ({
		page,
		baseURL,
		browser
	}) => {
		test.setTimeout(240_000);
		const member = await newMember(page, baseURL!, 'kira');
		const sent: ReachSettingsChange[] = [];
		page.on('request', (sending) => {
			if (sending.method() === 'PUT' && sending.url().endsWith('/api/admin/settings/reach')) {
				sent.push(sending.postDataJSON());
			}
		});
		const enabled = page.getByRole('switch', { name: 'Members may ask for an address' });
		const perMember = page.getByLabel('Sandboxes with reach per member');
		const ports = page.getByRole('group', { name: 'Ports', exact: true });
		const allowed = page.getByLabel('Allowed ports');
		const context = await browser.newContext({
			baseURL,
			storageState: await member.storageState()
		});
		const kira = await context.newPage();
		const card = kira
			.locator('[data-slot="card"]')
			.filter({ has: kira.locator('[data-slot="card-title"]', { hasText: /^Reach$/ }) });
		const asking = kira.getByRole('dialog', { name: 'Ask for reach' });

		try {
			const created = await member.post('/api/sandboxes', { data: { name: 'main' } });
			expect(created.status(), await created.text()).toBe(201);
			await expect
				.poll(async () => (await (await member.get('/api/sandboxes/main')).json()).state, {
					timeout: 90_000
				})
				.toBe('running');
			await networkSettled();

			await test.step('turn reach on for any port', async () => {
				await page.goto('/admin/settings/reach');
				await expect(enabled).not.toBeChecked();
				await expect(perMember).toHaveValue('1');
				await expect(ports.getByRole('radio', { name: 'Any port' })).toBeChecked();
				await expect(allowed).toHaveCount(0);
				await expect(settingsCard(page, 'Reach').getByText('Set in config')).toHaveCount(0);
				await enabled.click();
				await save(page);
				await expect(page.getByText('Saved the reach settings')).toBeVisible();
			});

			await test.step('the member asks while any port goes', async () => {
				await kira.goto('/sandboxes/main');
				await card.getByRole('button', { name: 'Ask for reach' }).click();
				await expect(asking.getByLabel('Ports')).toBeEditable();
			});

			await test.step('allow only 8080/tcp, to two sandboxes each', async () => {
				await ports.getByRole('radio', { name: 'Only these' }).click();
				const rule = 'At least one port, each as number/tcp or number/udp, not 22.';
				await expect(page.getByText(rule)).toBeVisible();
				await allowed.fill('8080/tcp 22/tcp');
				await expect(allowed).toHaveAccessibleDescription(rule);
				await expect(allowed).toHaveAttribute('aria-invalid', 'true');
				await expect(page.getByRole('button', { name: 'Save', exact: true })).toBeDisabled();
				await allowed.fill('8080/tcp, 8080/tcp');
				await perMember.fill('2');
				await save(page);
				await expect(page.getByText('Unsaved changes')).toBeHidden();
				await expect(allowed).toHaveValue('8080/tcp');
			});

			await test.step('the member is refused another port, with the reason', async () => {
				await asking.getByLabel('Ports').fill('9000/udp');
				await asking.getByRole('button', { name: 'Save reach' }).click();
				await expect(asking.getByRole('alert')).toContainText(
					'port 9000/udp is not offered; the admin allows 8080/tcp'
				);
				await expect(asking).toBeVisible();
				await asking.getByRole('button', { name: 'Cancel' }).click();
				await kira.reload();
				await card.getByRole('button', { name: 'Ask for reach' }).click();
				await expect(asking.getByRole('list', { name: 'Ports' }).getByRole('listitem')).toHaveText([
					'8080/tcp'
				]);
				await expect(asking.getByRole('textbox')).toHaveCount(0);
				await asking.getByRole('button', { name: 'Cancel' }).click();
			});

			await test.step('turn reach off, and the member is told', async () => {
				await enabled.click();
				await save(page);
				await expect(page.getByText('Unsaved changes')).toBeHidden();
				await kira.reload();
				await expect(
					card.getByRole('group', { name: 'Home network' }).getByText('Not offered on this Corral.')
				).toBeVisible();
				await expect(kira.getByRole('button', { name: 'Ask for reach' })).toHaveCount(0);
			});

			expect(sent).toEqual([
				{ enabled: true, maxPerMember: 1, ports: 'any' },
				{ enabled: true, maxPerMember: 2, ports: ['8080/tcp'] },
				{ enabled: false, maxPerMember: 2, ports: ['8080/tcp'] }
			]);
		} finally {
			await context.close();
			await page.request.put('/api/admin/settings/reach', { data: {} });
			await member.delete('/api/me');
			await member.dispose();
			await expect
				.poll(
					async () => {
						const all: OwnedSandbox[] = await (
							await page.request.get('/api/admin/sandboxes')
						).json();
						return all.filter((sandbox) => sandbox.owner.handle === 'kira').length;
					},
					{ timeout: 60_000 }
				)
				.toBe(0);
		}
	});

	test('shows each reach setting the config sets locked, and saves only the others', async ({
		page
	}) => {
		const sent: ReachSettingsChange[] = [];
		await page.route('**/api/admin/settings/reach', async (route) => {
			if (route.request().method() === 'GET') {
				await route.fulfill({ json: configuredReach });
			} else {
				sent.push(route.request().postDataJSON());
				await route.fulfill({
					status: 400,
					json: { error: 'invalid: reach.enabled is set in config' }
				});
			}
		});
		await page.goto('/admin/settings/reach');
		const enabled = page.getByRole('switch', { name: 'Members may ask for an address' });
		const perMember = page.getByLabel('Sandboxes with reach per member');
		const ports = page.getByRole('group', { name: 'Ports', exact: true });
		const allowed = page.getByLabel('Allowed ports');

		await expect(perMember).toHaveValue('2');
		await expect(perMember).toBeDisabled();
		await expect(perMember).toHaveAccessibleDescription(/^Set in config/);
		await expect(ports).toHaveAccessibleDescription('Set in config');
		await expect(ports.getByRole('radio', { name: 'Only these' })).toBeChecked();
		for (const choice of ['Any port', 'Only these']) {
			await expect(ports.getByRole('radio', { name: choice })).toBeDisabled();
		}
		await expect(allowed).toHaveValue('8080/tcp 53/udp');
		await expect(allowed).toBeDisabled();
		await expect(enabled).toBeEnabled();
		await expect(enabled).not.toHaveAccessibleDescription(/Set in config/);
		await expect(settingsCard(page, 'Reach').getByText('Set in config')).toHaveCount(2);

		await enabled.click();
		await save(page);
		await expect(page.getByRole('alert')).toHaveText('invalid: reach.enabled is set in config');
		expect(sent).toEqual([{ enabled: true, maxPerMember: null, ports: null }]);
		await page.getByRole('button', { name: 'Reset' }).click();
		await expect(enabled).not.toBeChecked();
		await expect(page.getByRole('alert')).toHaveCount(0);
	});

	test('shows each public setting the config sets locked, and saves the templates in order', async ({
		page
	}) => {
		const sent: { url: string; body: PublicSettingsChange }[] = [];
		await page.route('**/api/admin/settings/public', async (route) => {
			if (route.request().method() === 'GET') {
				await route.fulfill({ json: configuredPublic });
			} else {
				await route.fulfill({ status: 204 });
			}
		});
		page.on('request', (sending) => {
			if (sending.method() === 'PUT') {
				sent.push({ url: new URL(sending.url()).pathname, body: sending.postDataJSON() });
			}
		});
		await page.goto('/admin/settings/reach');
		const card = settingsCard(page, 'Public');
		const enabled = card.getByRole('switch', { name: 'Members may expose ports' });
		const perMember = card.getByLabel('Exposed ports per member');
		const templates = card.getByRole('group', { name: 'Hostname templates' });

		await expect(enabled).toBeChecked();
		await expect(enabled).toBeDisabled();
		await expect(enabled).toHaveAccessibleDescription(/^Set in config/);
		await expect(perMember).toHaveValue('4');
		await expect(perMember).toBeEditable();
		await expect(perMember).not.toHaveAccessibleDescription(/Set in config/);
		await expect(templates).toHaveAccessibleDescription(templatesHelp);
		expect(await templateValues(templates)).toEqual(defaultTemplates);
		await expect(card.getByText('Set in config')).toHaveCount(1);

		await templates.getByRole('button', { name: 'Add template' }).click();
		await expect(templates.getByLabel('Template 3', { exact: true })).toBeFocused();
		await page.keyboard.type('{{ sandbox }}-{{ user }}.{{ domain }}');
		await templates.getByRole('button', { name: 'Move template 3 up' }).click();
		await templates.getByRole('button', { name: 'Move template 2 up' }).click();
		await expect(templates.getByRole('button', { name: 'Move template 1 up' })).toBeDisabled();
		await expect(templates.getByRole('button', { name: 'Move template 3 down' })).toBeDisabled();
		await templates.getByRole('button', { name: 'Remove template 3' }).click();
		expect(await templateValues(templates)).toEqual([
			'{{ sandbox }}-{{ user }}.{{ domain }}',
			'{{ user }}.{{ domain }}'
		]);
		await perMember.fill('2');
		await save(page);
		await expect(page.getByText('Saved the reach settings')).toBeVisible();

		expect(sent).toEqual([
			{
				url: '/api/admin/settings/public',
				body: {
					enabled: null,
					maxPerMember: 2,
					templates: ['{{ sandbox }}-{{ user }}.{{ domain }}', '{{ user }}.{{ domain }}']
				}
			}
		]);
	});

	test('keeps exposing off in a Corral without a tunnel, saying why', async ({ page }) => {
		await page.route('**/api/admin/settings/public', (route) =>
			route.fulfill({
				json: {
					tunnelAvailable: false,
					enabled: { value: false, source: 'database' },
					maxPerMember: { value: 4, source: 'database' },
					templates: { value: ['{{ sandbox }}-{{ user }}.{{ domain }}'], source: 'config' }
				} satisfies PublicSettings
			})
		);
		await page.goto('/admin/settings/reach');
		const card = settingsCard(page, 'Public');
		const enabled = card.getByRole('switch', { name: 'Members may expose ports' });
		const templates = card.getByRole('group', { name: 'Hostname templates' });

		await expect(enabled).not.toBeChecked();
		await expect(enabled).toBeDisabled();
		await expect(enabled).toHaveAccessibleDescription('Set a tunnel in the config file first.');
		await expect(templates).toHaveAccessibleDescription(`Set in config ${templatesHelp}`);
		await expect(templates.getByLabel('Template 1', { exact: true })).toBeDisabled();
		for (const action of ['Add template', 'Move template 1 up', 'Remove template 1']) {
			await expect(templates.getByRole('button', { name: action })).toBeDisabled();
		}
	});

	test('shows under each template the hostname it gives the admin, or the sentence refusing it', async ({
		page
	}) => {
		const { username } = account('admin');
		const refusal = 'template 2: unknown name "prot"';
		await page.route('**/api/admin/settings/public', (route) =>
			route.fulfill({ json: configuredPublic })
		);
		const asked = await previewing(page, {
			[defaultTemplates[0]]: `${username}.corral.example`,
			[defaultTemplates[1]]: `q4m8x2k7w9t3r6z1-${username}.corral.example`,
			'{{ prot }}.{{ domain }}': { refusal }
		});
		await page.goto('/admin/settings/reach');
		const templates = settingsCard(page, 'Public').getByRole('group', {
			name: 'Hostname templates'
		});
		const second = templates.getByLabel('Template 2', { exact: true });

		await expect(templates.getByRole('listitem')).toHaveText([
			`→ ${username}.corral.example`,
			`→ q4m8x2k7w9t3r6z1-${username}.corral.example`
		]);
		await expect(second).toHaveAccessibleDescription(`q4m8x2k7w9t3r6z1-${username}.corral.example`);
		await second.fill('{{ prot }}');
		await second.fill('{{ prot }}.{{ domain }}');
		await expect(templates.getByRole('listitem')).toHaveText([
			`→ ${username}.corral.example`,
			refusal
		]);
		await expect(second).toHaveAccessibleDescription(refusal);
		expect(asked).toEqual([
			{ templates: defaultTemplates, user: username },
			{ templates: [defaultTemplates[0], '{{ prot }}.{{ domain }}'], user: username }
		]);
	});

	test('previews a template typed with spaces around it as saving sends it', async ({ page }) => {
		const { username } = account('admin');
		const trimmed = '{{ sandbox }}-{{ user }}.{{ domain }}';
		await page.route('**/api/admin/settings/public', (route) =>
			route.fulfill({ json: configuredPublic })
		);
		const asked = await previewing(page, {
			[defaultTemplates[0]]: `${username}.corral.example`,
			[defaultTemplates[1]]: `q4m8x2k7w9t3r6z1-${username}.corral.example`,
			[trimmed]: `main-${username}.corral.example`
		});
		await page.goto('/admin/settings/reach');
		const templates = settingsCard(page, 'Public').getByRole('group', {
			name: 'Hostname templates'
		});
		await expect(templates.getByRole('listitem')).toHaveCount(2);

		await templates.getByLabel('Template 1', { exact: true }).fill(`  ${trimmed} `);
		await expect(templates.getByRole('listitem')).toHaveText([
			`→ main-${username}.corral.example`,
			`→ q4m8x2k7w9t3r6z1-${username}.corral.example`
		]);
		expect(asked.at(-1)).toEqual({ templates: [trimmed, defaultTemplates[1]], user: username });
	});

	test('previews the templates through Corral, under its tunnel domain', async ({ page }) => {
		const { username } = account('admin');
		await page.goto('/admin/settings/reach');
		const templates = settingsCard(page, 'Public').getByRole('group', {
			name: 'Hostname templates'
		});

		await expect(templates.getByRole('listitem')).toHaveText([
			`→ ${username}.corral.example`,
			`→ q4m8x2k7w9t3r6z1-${username}.corral.example`
		]);
		await templates.getByRole('button', { name: 'Add template' }).click();
		await page.keyboard.type('{{ hash(8, user, sandbox) }}.{{ domain }}');
		await templates.getByLabel('Template 1', { exact: true }).fill('{{ prot }}.{{ domain }}');
		await expect(templates.getByRole('listitem')).toHaveText([
			'template 1: unknown name "prot"',
			`→ q4m8x2k7w9t3r6z1-${username}.corral.example`,
			'→ fc5b54f9.corral.example'
		]);
		await page.getByRole('button', { name: 'Reset' }).click();
	});

	test('refuses templates naming something unknown, with the sentence Corral answers', async ({
		page,
		baseURL
	}) => {
		const member = await newMember(page, baseURL!, 'iris');
		const refusal = 'invalid: template 1: unknown name "prot"';
		try {
			await page.goto('/admin/settings/reach');
			const templates = settingsCard(page, 'Public').getByRole('group', {
				name: 'Hostname templates'
			});
			await templates.getByLabel('Template 1', { exact: true }).fill('{{ prot }}.{{ domain }}');
			await save(page);
			await expect(page.getByRole('alert')).toHaveText(refusal);
			await page.getByRole('button', { name: 'Reset' }).click();

			await page.goto('/admin/people');
			await page
				.getByRole('table', { name: 'People' })
				.getByRole('button', { name: 'Actions for iris' })
				.click();
			await page.getByRole('menuitem', { name: 'Hostname templates…' }).click();
			const dialog = page.getByRole('dialog', { name: 'Hostname templates for iris' });
			await dialog.getByLabel('Template 1', { exact: true }).fill('{{ prot }}');
			await dialog.getByRole('button', { name: 'Save templates' }).click();
			await expect(dialog.getByRole('alert')).toHaveText(refusal);
			await expect(dialog.getByRole('radio', { name: 'Use their own' })).toBeChecked();
		} finally {
			await member.delete('/api/me');
			await member.dispose();
		}
	});

	test('lowers the ports each member may expose, and a member past it is refused the next', async ({
		page,
		baseURL
	}) => {
		test.setTimeout(240_000);
		const member = await newMember(page, baseURL!, 'nell');
		const sent: PublicSettingsChange[] = [];
		page.on('request', (sending) => {
			if (sending.method() === 'PUT' && sending.url().endsWith('/api/admin/settings/public')) {
				sent.push(sending.postDataJSON());
			}
		});
		const exposures = '/api/sandboxes/main/exposures';
		const anyone = (port: number): ExposeChange => ({
			port: { number: port, protocol: 'tcp' },
			kind: 'hostname',
			audience: 'anyone'
		});
		const card = settingsCard(page, 'Public');
		const perMember = card.getByLabel('Exposed ports per member');

		try {
			const created = await member.post('/api/sandboxes', { data: { name: 'main' } });
			expect(created.status(), await created.text()).toBe(201);
			await expect
				.poll(async () => (await (await member.get('/api/sandboxes/main')).json()).state, {
					timeout: 90_000
				})
				.toBe('running');
			await networkSettled();
			const first = await member.put(exposures, { data: anyone(8080) });
			expect(first.ok(), await first.text()).toBe(true);

			await page.goto('/admin/settings/reach');
			await expect(card.getByRole('switch', { name: 'Members may expose ports' })).toBeChecked();
			await expect(perMember).toHaveValue('4');
			await perMember.fill('1');
			await save(page);
			await expect(page.getByText('Saved the reach settings')).toBeVisible();

			const second = await member.put(exposures, { data: anyone(3000) });
			expect(second.status()).toBe(422);
			expect(await second.json()).toEqual({
				error: 'limit reached: you already expose 1 port, the most this Corral allows'
			});
			expect(sent).toEqual([{ enabled: null, maxPerMember: 1, templates: defaultTemplates }]);
		} finally {
			await page.request.put('/api/admin/settings/public', { data: {} });
			await member.delete('/api/me');
			await member.dispose();
			await expect
				.poll(
					async () => {
						const all: OwnedSandbox[] = await (
							await page.request.get('/api/admin/sandboxes')
						).json();
						return all.filter((sandbox) => sandbox.owner.handle === 'nell').length;
					},
					{ timeout: 60_000 }
				)
				.toBe(0);
		}
	});

	test('shares a required and an offered variable, which reach a member and their sandbox', async ({
		page,
		baseURL,
		browser
	}) => {
		test.setTimeout(240_000);
		await freshShared(page, 'TEAM_PROXY', 'GATEWAY_URL');
		const member = await newMember(page, baseURL!, 'ines');
		const key = test.info().outputPath('id_ed25519');
		execFileSync('ssh-keygen', ['-q', '-t', 'ed25519', '-N', '', '-C', 'ines@laptop', '-f', key]);
		const added = await member.post('/api/keys', {
			data: { label: 'laptop', publicKey: readFileSync(`${key}.pub`, 'utf8') }
		});
		expect(added.ok(), await added.text()).toBe(true);
		const table = page.getByRole('table', { name: 'Shared setup' });
		const sandbox = async (): Promise<Sandbox> => (await member.get('/api/sandboxes/main')).json();

		await test.step('offer a variable that new sandboxes get', async () => {
			await page.goto('/admin/settings/shared-setup');
			await page.getByRole('button', { name: 'Add variable' }).click();
			const dialog = page.getByRole('dialog', { name: 'Add a shared variable' });
			await dialog.getByLabel('Name').fill('TEAM_PROXY');
			await dialog.getByLabel('Value').fill('http://proxy.lan:3128');
			await dialog.getByRole('radio', { name: 'Offered, members attach it' }).click();
			await expect(dialog.getByRole('switch', { name: 'Attach to new sandboxes' })).toBeChecked();
			await dialog.getByRole('button', { name: 'Save entry' }).click();
			await expect(dialog).toBeHidden();
			await expect(entry(table, 'TEAM_PROXY')).toContainText('Offered');
		});

		await test.step('a sandbox the member creates comes with it', async () => {
			const created = await member.post('/api/sandboxes', { data: { name: 'main' } });
			expect(created.status(), await created.text()).toBe(201);
			const attached: AttachedEntry[] = await (
				await member.get('/api/sandboxes/main/setup')
			).json();
			expect(attached.map(({ entry }) => [entry.target, entry.shared])).toEqual([
				['TEAM_PROXY', 'offered']
			]);
			await expect.poll(async () => (await sandbox()).state, { timeout: 90_000 }).toBe('running');
			await networkSettled();
			await page.getByRole('button', { name: 'Refresh' }).click();
			await expect(entry(table, 'TEAM_PROXY').getByRole('cell').nth(3)).toHaveText('1');
		});

		await test.step('require a variable, which the member sees under Shared', async () => {
			await page.getByRole('button', { name: 'Add variable' }).click();
			const dialog = page.getByRole('dialog', { name: 'Add a shared variable' });
			await dialog.getByLabel('Name').fill('GATEWAY_URL');
			await dialog.getByLabel('Value').fill('https://llm.lan/v1');
			await expect(dialog.getByRole('radio', { name: 'Required for every sandbox' })).toBeChecked();
			await dialog.getByRole('button', { name: 'Save entry' }).click();
			await expect(dialog).toBeHidden();
			await expect(entry(table, 'GATEWAY_URL')).toContainText('Required');
			expect((await sandbox()).staleSetup).toBe(true);

			const context = await browser.newContext({
				baseURL,
				storageState: await member.storageState()
			});
			const setup = await context.newPage();
			await setup.goto('/setup');
			await expect(setup.getByRole('heading', { name: 'Shared' })).toBeVisible();
			const shared = setup.getByRole('list', { name: 'Shared' }).getByRole('listitem');
			await expect(shared.filter({ hasText: 'GATEWAY_URL' })).toContainText('Required');
			await expect(shared.filter({ hasText: 'TEAM_PROXY' })).toContainText('Offered');
			await context.close();
		});

		await test.step('restart, and the sandbox has both', async () => {
			const restarted = await member.post('/api/sandboxes/main/restart', {
				headers: { 'Content-Type': 'application/json' }
			});
			expect(restarted.ok(), await restarted.text()).toBe(true);
			await expect
				.poll(
					async () => {
						const { state, staleSetup } = await sandbox();
						return { state, staleSetup };
					},
					{ timeout: 90_000 }
				)
				.toEqual({ state: 'running', staleSetup: false });
			await networkSettled();
			const { ssh } = await sandbox();
			const destination = ['-p', String(ssh.port), `${ssh.username}@${ssh.host}`];
			expect(await sshOutput(destination, key, 'printenv GATEWAY_URL')).toBe('https://llm.lan/v1');
			expect(await sshOutput(destination, key, 'printenv TEAM_PROXY')).toBe(
				'http://proxy.lan:3128'
			);
		});

		await test.step('delete both, each after typing its name', async () => {
			for (const name of ['GATEWAY_URL', 'TEAM_PROXY']) {
				await table.getByRole('button', { name: `Actions for ${name}` }).click();
				await page.getByRole('menuitem', { name: 'Delete…' }).click();
				const confirm = page.getByRole('alertdialog', { name: `Delete ${name}?` });
				const remove = confirm.getByRole('button', { name: 'Delete variable' });
				await expect(remove).toBeDisabled();
				await confirm.getByLabel(`Type ${name} to confirm`).fill(name);
				await remove.click();
				await expect(confirm).toBeHidden();
				await expect(entry(table, name)).toHaveCount(0);
			}
			const targets = (await sharedSetup(page)).map((shared) => shared.target);
			expect(targets).not.toContain('GATEWAY_URL');
			expect(targets).not.toContain('TEAM_PROXY');
		});

		const deleted = await member.delete('/api/me');
		expect(deleted.ok(), await deleted.text()).toBe(true);
		await member.dispose();
		await expect
			.poll(
				async () => {
					const all: OwnedSandbox[] = await (await page.request.get('/api/admin/sandboxes')).json();
					return all.filter((sandbox) => sandbox.owner.handle === 'ines').length;
				},
				{ timeout: 60_000 }
			)
			.toBe(0);
	});

	test('refuses requiring a name a member has, saying so under the choice', async ({
		page,
		baseURL
	}) => {
		await freshShared(page, 'ANTHROPIC_BASE_URL');
		const member = await newMember(page, baseURL!, 'jules');
		const own = await member.post('/api/setup', {
			data: {
				kind: 'variable',
				target: 'ANTHROPIC_BASE_URL',
				secret: false,
				applyToNew: true,
				value: { text: 'https://mine.example' }
			}
		});
		expect(own.status(), await own.text()).toBe(201);

		await page.goto('/admin/settings/shared-setup');
		await page.getByRole('button', { name: 'Add variable' }).click();
		const dialog = page.getByRole('dialog', { name: 'Add a shared variable' });
		await dialog.getByLabel('Name').fill('ANTHROPIC_BASE_URL');
		await dialog.getByLabel('Value').fill('https://llm.lan');
		await dialog.getByRole('button', { name: 'Save entry' }).click();
		const choice = dialog.getByRole('group', { name: 'Shared as' });
		await expect(choice.getByRole('alert')).toContainText(
			'variable ANTHROPIC_BASE_URL is also set by jules; ask them to rename theirs first'
		);
		const targets = async () => (await sharedSetup(page)).map((shared) => shared.target);
		expect(await targets()).not.toContain('ANTHROPIC_BASE_URL');

		await dialog.getByRole('radio', { name: 'Offered, members attach it' }).click();
		await expect(choice.getByRole('alert')).toHaveCount(0);
		await dialog.getByRole('button', { name: 'Save entry' }).click();
		await expect(dialog).toBeHidden();
		const table = page.getByRole('table', { name: 'Shared setup' });
		await expect(table.getByRole('columnheader').nth(1)).toHaveText('Shared as');
		const offered = entry(table, 'ANTHROPIC_BASE_URL');
		await expect(offered.getByRole('cell').nth(4)).toHaveText('jules');

		await offered.getByRole('button', { name: 'Actions for ANTHROPIC_BASE_URL' }).click();
		await page.getByRole('menuitem', { name: 'Edit' }).click();
		const editing = page.getByRole('dialog', { name: 'Edit ANTHROPIC_BASE_URL' });
		await expect(editing.getByLabel('Value')).toHaveValue('https://llm.lan');
		await expect(editing.getByRole('radio', { name: 'Offered, members attach it' })).toBeChecked();
		await editing.getByRole('radio', { name: 'Required for every sandbox' }).click();
		await editing.getByRole('button', { name: 'Save entry' }).click();
		await expect(
			editing.getByRole('group', { name: 'Shared as' }).getByRole('alert')
		).toContainText('is also set by jules');
		await editing.getByRole('button', { name: 'Cancel' }).click();
		await expect(editing).toBeHidden();
		await expect(offered.getByRole('cell').nth(1)).toHaveText('Offered');

		const { id } = (await sharedSetup(page)).find(
			(shared) => shared.target === 'ANTHROPIC_BASE_URL'
		)!;
		const removed = await page.request.delete(`/api/admin/settings/shared-setup/${id}`);
		expect(removed.ok(), await removed.text()).toBe(true);
		const deleted = await member.delete('/api/me');
		expect(deleted.ok(), await deleted.text()).toBe(true);
		await member.dispose();
	});

	test('saves the shared addresses, which a member sees locked in the LLM providers preset', async ({
		page,
		baseURL,
		browser
	}) => {
		const card = page.getByRole('region', { name: 'Addresses for every sandbox' });
		await page.goto('/admin/settings/shared-setup');
		await expect(card).toContainText('No shared addresses');
		await card.getByLabel('Anthropic base URL').fill('https://llm.home.example');
		await card.getByRole('button', { name: 'Use this address for every provider' }).click();
		await expect(card.getByLabel('OpenAI base URL')).toHaveValue('https://llm.home.example');
		await card.getByLabel('OpenAI base URL').fill('https://llm.home.example/openai');
		await card.getByRole('button', { name: 'Save', exact: true }).click();
		await expect(page.getByText('Saved the shared addresses')).toBeVisible();
		await expect(card).toContainText(
			'Anthropic through https://llm.home.example, OpenAI through https://llm.home.example/openai'
		);
		const table = page.getByRole('table', { name: 'Shared setup' });
		for (const name of ['ANTHROPIC_BASE_URL', 'OPENAI_BASE_URL']) {
			await expect(entry(table, name)).toContainText('Required');
		}

		const context = await browser.newContext({ baseURL, storageState: session('member') });
		const bob = await context.newPage();
		await bob.goto('/setup');
		await bob.getByRole('button', { name: /LLM providers$/ }).click();
		const dialog = bob.getByRole('dialog', { name: 'LLM providers' });
		const anthropic = dialog.getByRole('group', { name: 'Anthropic' });
		for (const [provider, url] of [
			['Anthropic', 'https://llm.home.example'],
			['OpenAI', 'https://llm.home.example/openai']
		]) {
			const group = dialog.getByRole('group', { name: provider });
			await expect(group.getByLabel('Base URL')).toHaveValue(url);
			await expect(group.getByLabel('Base URL')).toBeDisabled();
			await expect(group).toContainText('Set by the admin');
		}
		await expect(
			dialog.getByRole('button', { name: 'Use this address for every provider' })
		).toHaveCount(0);
		await anthropic.getByLabel('Key', { exact: true }).fill('sk-ant-e2e-bob');
		await dialog.getByRole('button', { name: 'Save providers' }).click();
		await expect(dialog).toBeHidden();
		await expect(bob.getByText('Saved the LLM providers')).toBeVisible();

		const listed: SetupEntry[] = await (await context.request.get('/api/setup')).json();
		const llm = listed
			.filter((held) => /^(ANTHROPIC|OPENAI)_/.test(held.target))
			.map(({ target, shared, secret }) => ({ target, shared, secret }));
		expect(llm).toEqual(
			expect.arrayContaining([
				{ target: 'ANTHROPIC_BASE_URL', shared: 'required', secret: false },
				{ target: 'OPENAI_BASE_URL', shared: 'required', secret: false },
				{ target: 'ANTHROPIC_AUTH_TOKEN', shared: null, secret: true },
				{ target: 'ANTHROPIC_API_KEY', shared: null, secret: true }
			])
		);
		expect(llm).toHaveLength(4);
		for (const held of listed) {
			if (held.shared === null && held.target.startsWith('ANTHROPIC_')) {
				const removed = await context.request.delete(`/api/setup/${held.id}`);
				expect(removed.ok(), await removed.text()).toBe(true);
			}
		}
		await context.close();

		await card.getByLabel('Anthropic base URL').fill('');
		await card.getByLabel('OpenAI base URL').fill('');
		await card.getByRole('button', { name: 'Save', exact: true }).click();
		await expect(card).toContainText('No shared addresses');
		const targets = (await sharedSetup(page)).map((shared) => shared.target);
		expect(targets).not.toContain('ANTHROPIC_BASE_URL');
		expect(targets).not.toContain('OPENAI_BASE_URL');
	});
});

const builtin: CatalogSettings = {
	images: [
		{
			key: 'ubuntu',
			label: 'Ubuntu 24.04',
			reference: 'ghcr.io/adamaq01/corral-sandbox',
			description: '',
			enabled: true,
			source: 'builtin'
		}
	],
	sizes: [
		{
			key: 'small',
			label: 'Small: 2 CPUs, 4 GiB',
			cpuRequest: '500m',
			cpuLimit: '2',
			memoryRequest: '1Gi',
			memoryLimit: '4Gi',
			homeSize: '10Gi',
			enabled: true,
			source: 'builtin'
		}
	],
	namedImages: null,
	namedImagesSource: 'database',
	defaultImage: 'ubuntu',
	defaultSize: 'small',
	defaultsSource: 'database',
	defaultsFellBack: false,
	shadowedImages: [],
	shadowedSizes: []
};

const configuredReach: ReachSettings = {
	enabled: { value: false, source: 'database' },
	maxPerMember: { value: 2, source: 'config' },
	ports: { value: ['8080/tcp', '53/udp'], source: 'config' }
};

const defaultTemplates = ['{{ user }}.{{ domain }}', '{{ random(16) }}-{{ user }}.{{ domain }}'];

const templatesHelp =
	'Jinja templates, tried first to last: {{ user }}, {{ sandbox }}, {{ port }}, {{ domain }}, random(16), hash(16, user, sandbox).';

const configuredPublic: PublicSettings = {
	tunnelAvailable: true,
	enabled: { value: true, source: 'config' },
	maxPerMember: { value: 4, source: 'database' },
	templates: { value: defaultTemplates, source: 'database' }
};

/** The card of the settings page titled `title`. */
function settingsCard(page: Page, title: string): Locator {
	return page.locator('[data-slot="card"]').filter({
		has: page.locator('[data-slot="card-title"]', { hasText: new RegExp(`^${title}$`) })
	});
}

/** The templates `list` holds, in order. */
function templateValues(list: Locator): Promise<string[]> {
	return list
		.getByRole('textbox')
		.evaluateAll((inputs) => inputs.map((input) => (input as HTMLInputElement).value));
}

/** The row of `table` whose key, or registry, is exactly `key`. */
function entry(table: Locator, key: string): Locator {
	return table.getByRole('row').filter({ has: table.page().getByText(key, { exact: true }) });
}

async function save(page: Page) {
	await page.getByRole('button', { name: 'Save', exact: true }).click();
}

async function addSize(page: Page, size: Size) {
	await page.getByRole('button', { name: 'Add size' }).click();
	const dialog = page.getByRole('dialog', { name: 'Add size' });
	await dialog.getByLabel('Key').fill(size.key);
	await dialog.getByLabel('Label').fill(size.label);
	await dialog.getByLabel('CPU request').fill(size.cpuRequest);
	await dialog.getByLabel('CPU limit').fill(size.cpuLimit);
	await dialog.getByLabel('Memory request').fill(size.memoryRequest);
	await dialog.getByLabel('Memory limit').fill(size.memoryLimit);
	await dialog.getByLabel('Home size').fill(size.homeSize);
	await dialog.getByRole('button', { name: 'Add size' }).click();
	await expect(dialog).toBeHidden();
}

async function catalog(member: APIRequestContext): Promise<Catalog> {
	const response = await member.get('/api/catalog');
	expect(response.ok(), await response.text()).toBe(true);
	return response.json();
}

async function sharedSetup(page: Page): Promise<SharedEntry[]> {
	const response = await page.request.get('/api/admin/settings/shared-setup');
	expect(response.ok(), await response.text()).toBe(true);
	return response.json();
}

/** Deletes the shared entries named `targets` that a failed run left, so a test run again starts clean. */
async function freshShared(page: Page, ...targets: string[]) {
	for (const shared of await sharedSetup(page)) {
		if (targets.includes(shared.target)) {
			const removed = await page.request.delete(`/api/admin/settings/shared-setup/${shared.id}`);
			expect(removed.ok(), await removed.text()).toBe(true);
		}
	}
}

/** A member signed in with a local account made for one test, which deletes it with `/api/me`. */
async function newMember(page: Page, baseURL: string, username: string) {
	const account = { username, password: randomBytes(18).toString('base64') };
	await freshAccount(page.request, account, 'member');
	const member = await request.newContext({ baseURL });
	const signedIn = await member.post('/auth/local/login', { data: account });
	expect(signedIn.ok(), await signedIn.text()).toBe(true);
	return member;
}
