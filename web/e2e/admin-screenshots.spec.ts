import type { Page } from '@playwright/test';
import type {
	CatalogSettings,
	EngineEvent,
	Fact,
	LimitsSettings,
	LocalAccount,
	OwnedSandbox,
	Provider,
	PublicSettings,
	ReachSettings,
	RegistriesSettings,
	SandboxDetails,
	SandboxStatus,
	SharedEntry,
	User
} from '../src/lib/api/generated/index.js';
import { expect, test } from './fixtures';
import { inEveryView } from './views';

const days = (n: number) => new Date(Date.UTC(2026, 10, 22 - n, 9, 30)).toISOString();

const users: User[] = [
	user('ada', 'admin', 'active', 'ada@example.com', 40, 'local'),
	{
		...user('bob', 'member', 'active', 'bob.the.builder@example.com', 31, 'local'),
		allowance: { maxSandboxes: 8 },
		hostnameTemplates: [
			'{{ sandbox }}-{{ user }}.{{ domain }}',
			'{{ hash(12, user, sandbox, port) }}.{{ domain }}'
		]
	},
	user('grace-hopper', 'member', 'disabled', null, 12, 'sso'),
	user('linus', 'member', 'deleting', 'linus@example.com', 3, 'sso')
];

const accounts: LocalAccount[] = [
	{ username: 'ada', role: 'admin', createdAt: days(40), yours: true },
	{ username: 'bob', role: 'member', createdAt: days(31), yours: false },
	{ username: 'carol', role: 'member', createdAt: days(1), yours: false }
];

const providers: Provider[] = [
	{
		id: 'local',
		label: 'Local account',
		kind: 'password',
		login: '/auth/local/login',
		accounts: '/auth/local/accounts',
		opkssh: null
	},
	{
		id: 'sso',
		label: 'Single sign-on',
		kind: 'redirect',
		login: '/auth/sso/start',
		accounts: null,
		opkssh: null
	}
];

const publicSettings: PublicSettings = {
	tunnelAvailable: true,
	enabled: { value: true, source: 'config' },
	maxPerMember: { value: 4, source: 'database' },
	templates: {
		value: [
			'{{ user }}.{{ domain }}',
			'{{ random(16) }}-{{ user }}.{{ domain }}',
			'{{ hash(16, user, sandbox) }}.{{ domain }}'
		],
		source: 'database'
	}
};

const limits: LimitsSettings = {
	maxSandboxesPerMember: { value: 5, source: 'database' },
	maxRunning: { value: 6, source: 'database' }
};

const catalog: CatalogSettings = {
	images: [
		{
			key: 'ubuntu',
			label: 'Ubuntu 24.04',
			reference: 'ghcr.io/adamaq01/corral-sandbox:1.4',
			description: '',
			enabled: true,
			source: 'config'
		},
		{
			key: 'tools',
			label: 'Ubuntu with tools',
			reference: 'ghcr.io/acme/sandbox-tools:2026.11',
			description: 'Node, Python and Go',
			enabled: true,
			source: 'database'
		},
		{
			key: 'legacy',
			label: 'Ubuntu 22.04',
			reference: 'ghcr.io/acme/sandbox:22.04',
			description: '',
			enabled: false,
			source: 'database'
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
			source: 'config'
		},
		{
			key: 'large',
			label: 'Large: 8 CPUs, 16 GiB',
			cpuRequest: '2',
			cpuLimit: '8',
			memoryRequest: '4Gi',
			memoryLimit: '16Gi',
			homeSize: '50Gi',
			enabled: true,
			source: 'database'
		}
	],
	namedImages: { registries: ['ghcr.io/acme', 'docker.io/library'], maxSize: '4Gi' },
	namedImagesSource: 'database',
	defaultImage: 'tools',
	defaultSize: 'small',
	defaultsSource: 'database',
	defaultsFellBack: false,
	shadowedImages: ['ubuntu'],
	shadowedSizes: []
};

const registries: RegistriesSettings = {
	registries: [
		{
			registry: 'ghcr.io',
			username: 'corral-bot',
			passwordEnv: 'CORRAL_GHCR_TOKEN',
			plainHttp: false,
			source: 'config',
			passwordSet: true
		},
		{
			registry: 'harbor.example.com',
			username: 'robot$corral',
			passwordEnv: 'HARBOR_TOKEN',
			plainHttp: false,
			source: 'database',
			passwordSet: false
		},
		{
			registry: 'registry.lan:5000',
			username: null,
			passwordEnv: null,
			plainHttp: true,
			source: 'database',
			passwordSet: false
		}
	],
	shadowed: ['ghcr.io']
};

const sharedSetup: SharedEntry[] = [
	sharedEntry({
		target: 'ANTHROPIC_BASE_URL',
		shared: 'required',
		value: { shown: 'text', text: 'https://llm.homelab.lan', setAt: days(12), size: 23 }
	}),
	sharedEntry({
		target: 'LITELLM_TOKEN',
		shared: 'required',
		secret: true,
		value: { shown: 'masked', length: 51, head: 'sk-', tail: 'q9Xw', setAt: days(12), size: 51 }
	}),
	sharedEntry({
		kind: 'file',
		target: '.config/pip/pip.conf',
		shared: 'offered',
		template: true,
		attached: 3,
		shadowedBy: ['bob', 'grace-hopper'],
		references: ['PIP_INDEX_URL'],
		value: {
			shown: 'text',
			text: '[global]\nindex-url = {{ PIP_INDEX_URL }}\n',
			setAt: days(4),
			size: 41
		}
	}),
	sharedEntry({
		kind: 'file',
		target: 'bin/homelab-ca-trust',
		shared: 'offered',
		executable: true,
		applyToNew: false,
		value: { shown: 'text', text: '#!/bin/sh\n', setAt: days(2), size: 10 }
	})
];

const sandboxes: OwnedSandbox[] = [
	{
		...sandbox('ada', 'main', 'dev', 'small', true, { state: 'running' }, 39),
		reach: {
			requested: [
				{ number: 8080, protocol: 'tcp' },
				{ number: 9000, protocol: 'udp' }
			],
			ports: [
				{ number: 8080, protocol: 'tcp' },
				{ number: 9000, protocol: 'udp' }
			],
			address: '192.168.2.241',
			pending: false,
			stale: false
		}
	},
	{
		...sandbox('ada', 'scratch', 'dev', 'small', false, { state: 'sleeping' }, 20),
		deleteAt: '2026-11-24T18:40:00Z'
	},
	{
		...sandbox('bob', 'main', 'dev', 'small', true, { state: 'starting' }, 1),
		staleSetup: true,
		reach: {
			requested: [{ number: 3000, protocol: 'tcp' }],
			ports: [{ number: 3000, protocol: 'tcp' }],
			address: null,
			pending: true,
			stale: false
		}
	},
	sandbox(
		'grace-hopper',
		'compiler',
		'dev',
		'small',
		true,
		{ state: 'failed', detail: 'the image could not be pulled' },
		10
	),
	sandbox('linus', 'kernel', 'dev', 'small', true, { state: 'deleting' }, 3)
];

const id = 'sbx-4f2a9c1e7b3d';
const at = (minutes: number) => new Date(Date.UTC(2026, 10, 22, 10, minutes, 12)).toISOString();

const failing: SandboxDetails = {
	sandbox: {
		...sandbox(
			'grace-hopper',
			'compiler',
			'dev',
			'small',
			true,
			{ state: 'failed', detail: 'Pod is not ready' },
			10
		),
		reach: {
			requested: [
				{ number: 8080, protocol: 'tcp' },
				{ number: 9000, protocol: 'udp' }
			],
			ports: [{ number: 8080, protocol: 'tcp' }],
			address: '192.168.2.241',
			pending: false,
			stale: false
		}
	},
	facts: [
		fact('Namespace', 'corral-sandboxes'),
		fact('Sandbox', id),
		fact('Sandbox ready', 'False: PodFailed, Pod is not ready'),
		fact('Pod', id),
		fact('Node', 'homelab-worker-2'),
		fact('Phase', 'Running'),
		fact('Pod started', '2026-11-22 10:02:41 UTC'),
		fact('Restarts', '4'),
		fact(
			'Container state',
			'Waiting: CrashLoopBackOff, back-off 1m20s restarting failed container'
		),
		fact('Last termination', 'Terminated: OOMKilled, exit code 137, at 2026-11-22 10:11:05 UTC'),
		fact('Image', 'ghcr.io/adamaq01/corral-sandbox:1.4'),
		fact('Image digest', 'sha256:9b1c4e0d8f2a7c3b6e5d4f1a0b9c8d7e6f5a4b3c2d1e0f9a8b7c6d5e4f3a2b1c'),
		fact('Home volume claim', `home-${id}`),
		fact('Home volume size', '20Gi'),
		fact('Storage class', 'longhorn'),
		fact('Home volume', 'pvc-0c6b2f9e-3d4a-4e8b-9f1c-7a2d5e8b1c4f'),
		fact('Home volume phase', 'Bound'),
		fact('Condition Ready', 'False: ContainersNotReady, containers with unready status: [sandbox]'),
		fact('Condition PodScheduled', 'True')
	],
	events: [
		event(
			12,
			'warning',
			`Pod ${id}`,
			'BackOff',
			'Back-off restarting failed container sandbox (9 times)'
		),
		event(
			11,
			'normal',
			`Pod ${id}`,
			'Pulled',
			'Container image "ghcr.io/adamaq01/corral-sandbox:1.4" already present on machine'
		),
		event(
			11,
			'warning',
			`Pod ${id}`,
			'OOMKilling',
			'Memory cgroup out of memory: killed process 4127 (cc1plus)'
		),
		event(3, 'normal', `Pod ${id}`, 'Started', 'Started container sandbox'),
		event(
			2,
			'normal',
			`Pod ${id}`,
			'Scheduled',
			`Successfully assigned corral-sandboxes/${id} to homelab-worker-2`
		),
		event(
			1,
			'normal',
			`PersistentVolumeClaim home-${id}`,
			'ProvisioningSucceeded',
			`Successfully provisioned volume pvc-0c6b2f9e-3d4a-4e8b-9f1c-7a2d5e8b1c4f`
		)
	]
};

const sleeping: SandboxDetails = {
	sandbox: sandboxes[1],
	facts: [
		fact('Container', 'corral-sbx-7d0e3b5a91c2'),
		fact('Container ID', '5f0d2c8e1b7a4f3e9c6d0b2a8e1f7c4d3b9a6e2f0c8d1b5a7e4f3c2d9b0a6e1f'),
		fact('State', 'exited'),
		fact('Started', '2026-11-21 09:12:40 UTC'),
		fact('Finished', '2026-11-21 18:40:09 UTC'),
		fact('Exit code', '143'),
		fact('Restarts', '0'),
		fact('Network', 'corral-sandboxes'),
		fact('Image', 'corral-sandbox:dev'),
		fact('Home volume', 'corral-home-sbx-7d0e3b5a91c2'),
		fact('Volume driver', 'local')
	],
	events: []
};

function fact(label: string, value: string | null): Fact {
	return { label, value };
}

function event(
	minute: number,
	kind: EngineEvent['kind'],
	object: string,
	reason: string,
	message: string
): EngineEvent {
	return { at: at(minute), kind, object, reason, message };
}

/** The API answering `path` with `body`, so each screenshot shows the same rows. */
async function answer(page: Page, path: string, body: unknown, status = 200) {
	await page.route(path, (route) =>
		route.request().method() === 'GET' ? route.fulfill({ status, json: body }) : route.fallback()
	);
}

inEveryView((look) => {
	test.use({ role: 'admin' });

	test('people', async ({ page }) => {
		await answer(page, '/auth/providers', providers);
		await answer(page, '/api/admin/users', users);
		await answer(page, '/auth/local/accounts', accounts);
		await answer(page, '/api/admin/settings/limits', limits);
		await answer(page, '/api/admin/settings/public', publicSettings);
		await page.goto('/admin/people');
		const people = page.getByRole('table', { name: 'People' });
		await expect(people.getByRole('row', { name: /carol/ })).toContainText('Not signed in yet');
		await look(page, 'people');

		const actions = people.getByRole('button', { name: 'Actions for bob' });
		await actions.click();
		await page.getByRole('menuitem', { name: 'Delete user' }).click();
		await page.getByRole('alertdialog').waitFor();
		await look(page, 'people-delete');

		await page.keyboard.press('Escape');
		await page.getByRole('alertdialog').waitFor({ state: 'hidden' });
		await actions.click();
		await page.getByRole('menuitem', { name: 'Disable user' }).click();
		await page.getByRole('alertdialog').waitFor();
		await look(page, 'people-disable');

		await page.keyboard.press('Escape');
		await page.getByRole('alertdialog').waitFor({ state: 'hidden' });
		await actions.click();
		await page.getByRole('menuitem', { name: 'Sandbox allowance…' }).click();
		await page.getByRole('dialog').waitFor();
		await look(page, 'people-allowance');

		await page.keyboard.press('Escape');
		await page.getByRole('dialog').waitFor({ state: 'hidden' });
		await actions.click();
		await page.getByRole('menuitem', { name: 'Hostname templates…' }).click();
		await expect(
			page.getByRole('dialog', { name: 'Hostname templates for bob' }).getByRole('listitem')
		).toHaveText(['→ main-bob.corral.example', '→ fc23d6a68b60.corral.example']);
		await look(page, 'people-templates');

		await page.keyboard.press('Escape');
		await page.getByRole('dialog').waitFor({ state: 'hidden' });
		await page.getByRole('button', { name: 'New local account' }).click();
		await page.getByRole('dialog').waitFor();
		await look(page, 'people-new-account');
	});

	test('people, empty', async ({ page }) => {
		await answer(page, '/api/admin/users', []);
		await answer(page, '/auth/local/accounts', []);
		await answer(page, '/api/admin/settings/limits', limits);
		await answer(page, '/api/admin/settings/public', publicSettings);
		await page.goto('/admin/people');
		await page.getByText('No one yet').waitFor();
		await look(page, 'people-empty');
	});

	test('settings, catalog', async ({ page }) => {
		await answer(page, '/api/admin/settings/catalog', catalog);
		await page.goto('/admin/settings/catalog');
		await page.getByRole('table', { name: 'Sizes' }).getByText('large', { exact: true }).waitFor();
		await look(page, 'settings-catalog');

		await page.getByRole('button', { name: 'Add size' }).click();
		const dialog = page.getByRole('dialog', { name: 'Add size' });
		await dialog.getByLabel('Key').fill('small');
		await dialog.getByRole('alert').waitFor();
		await look(page, 'settings-catalog-size', { fullPage: false });
	});

	test('settings, catalog, built in', async ({ page }) => {
		await answer(page, '/api/admin/settings/catalog', {
			...catalog,
			images: [{ ...catalog.images[0], source: 'builtin' }],
			sizes: [{ ...catalog.sizes[0], source: 'builtin' }],
			namedImages: null,
			defaultImage: 'ubuntu',
			shadowedImages: []
		} satisfies CatalogSettings);
		await page.goto('/admin/settings/catalog');
		await page.getByText('Corral offers this until you add your own.').first().waitFor();
		await look(page, 'settings-catalog-builtin');
	});

	test('settings, limits', async ({ page }) => {
		await answer(page, '/api/admin/settings/limits', {
			...limits,
			maxRunning: { value: 4, source: 'config' }
		} satisfies LimitsSettings);
		await page.goto('/admin/settings/limits');
		await expect(page.getByLabel('Running at once')).toBeDisabled();
		await look(page, 'settings-limits');
	});

	test('settings, reach', async ({ page }) => {
		await answer(page, '/api/admin/settings/reach', {
			enabled: { value: true, source: 'database' },
			maxPerMember: { value: 2, source: 'config' },
			ports: { value: ['8080/tcp', '53/udp'], source: 'database' }
		} satisfies ReachSettings);
		await answer(page, '/api/admin/settings/public', {
			...publicSettings,
			tunnelAvailable: false,
			enabled: { value: false, source: 'database' }
		} satisfies PublicSettings);
		await page.goto('/admin/settings/reach');
		await expect(page.getByLabel('Sandboxes with reach per member')).toBeDisabled();
		await expect(page.getByLabel('Allowed ports')).toHaveValue('8080/tcp 53/udp');
		await expect(page.getByRole('switch', { name: 'Members may expose ports' })).toBeDisabled();
		await look(page, 'settings-reach');
	});

	test('settings, reach, public', async ({ page }) => {
		await answer(page, '/api/admin/settings/reach', {
			enabled: { value: false, source: 'database' },
			maxPerMember: { value: 1, source: 'database' },
			ports: { value: 'any', source: 'database' }
		} satisfies ReachSettings);
		await answer(page, '/api/admin/settings/public', publicSettings);
		await page.goto('/admin/settings/reach');
		await expect(page.getByLabel('Template 3', { exact: true })).toHaveValue(
			'{{ hash(16, user, sandbox) }}.{{ domain }}'
		);
		await expect(
			page.getByRole('group', { name: 'Hostname templates' }).getByRole('listitem')
		).toHaveText([
			'→ ada.corral.example',
			'→ q4m8x2k7w9t3r6z1-ada.corral.example',
			'→ fc5b54f97546de67.corral.example'
		]);
		await look(page, 'settings-reach-public');
	});

	test('settings, registries', async ({ page }) => {
		await answer(page, '/api/admin/settings/registries', registries);
		await page.goto('/admin/settings/registries');
		await page.getByText('Variable not set').waitFor();
		await look(page, 'settings-registries');
	});

	test('settings, shared setup', async ({ page }) => {
		await answer(page, '/api/admin/settings/shared-setup', sharedSetup);
		await page.goto('/admin/settings/shared-setup');
		await page.getByRole('table', { name: 'Shared setup' }).getByText('LITELLM_TOKEN').waitFor();
		await page.getByText('Anthropic through https://llm.homelab.lan').waitFor();
		await look(page, 'settings-shared-setup');

		await page.getByRole('button', { name: 'Add variable' }).click();
		await page.getByRole('dialog', { name: 'Add a shared variable' }).waitFor();
		await look(page, 'settings-shared-setup-add', { fullPage: false });

		await page.keyboard.press('Escape');
		await page.getByRole('dialog').waitFor({ state: 'hidden' });
		const card = page.getByRole('region', { name: 'Addresses for every sandbox' });
		await card.getByRole('button', { name: 'Use this address for every provider' }).click();
		await expect(card.getByLabel('OpenAI base URL')).toHaveValue('https://llm.homelab.lan');
		await page.evaluate(() => window.scrollTo(0, 0));
		await look(page, 'settings-shared-llm', { fullPage: false });
	});

	test('all sandboxes', async ({ page }) => {
		await answer(page, '/api/admin/sandboxes', sandboxes);
		await page.goto('/admin/sandboxes');
		await page.getByRole('row', { name: /kernel/ }).waitFor();
		const detail = page.getByText('the image could not be pulled');
		await expect(detail).toBeVisible();
		expect(await detail.evaluate((text) => text.scrollWidth <= text.clientWidth)).toBe(true);
		const row = (fullName: string) =>
			page
				.getByRole('row')
				.filter({ has: page.getByRole('link', { name: `${fullName} details` }) });
		const reach = (fullName: string, ports: string | RegExp) =>
			row(fullName).getByTitle(ports).filter({ visible: true });
		await expect(
			page.getByRole('columnheader', { name: 'Reach', includeHidden: true })
		).toBeAttached();
		await expect(reach('main.ada', '8080/tcp, 9000/udp')).toHaveText('192.168.2.241');
		await expect(reach('main.bob', '3000/tcp')).toHaveText(/pending$/);
		await expect(reach('scratch.ada', /\/(tcp|udp)/)).toHaveCount(0);
		await look(page, 'admin-sandboxes');

		const actions = page.getByRole('button', { name: 'Actions for main.ada' });
		await actions.click();
		await page.getByRole('menu').waitFor();
		await look(page, 'admin-sandboxes-actions');

		await page.keyboard.press('Escape');
		await page.getByRole('menu').waitFor({ state: 'hidden' });
		await actions.click();
		await page.getByRole('menuitem', { name: 'Delete sandbox…' }).click();
		await page.getByRole('alertdialog').waitFor();
		await look(page, 'admin-sandboxes-delete');
	});

	test('all sandboxes, empty', async ({ page }) => {
		await answer(page, '/api/admin/sandboxes', []);
		await page.goto('/admin/sandboxes');
		await page.getByText('No sandboxes yet').waitFor();
		await look(page, 'admin-sandboxes-empty');
	});

	test('sandbox details', async ({ page }) => {
		await answer(page, '/api/admin/sandboxes', sandboxes);
		await answer(page, '/api/admin/sandboxes/grace-hopper/compiler', failing);
		await page.goto('/admin/sandboxes');
		await page.getByRole('link', { name: 'compiler.grace-hopper details' }).click();
		await expect(page).toHaveURL('/admin/sandboxes/grace-hopper/compiler');
		await page.getByText('OOMKilling').waitFor();
		await expect(page.locator('header').filter({ hasText: 'SSH username' })).toHaveText(
			/^\s*compiler\s*Failed\s*Default\s*GH\s*grace-hopper\s*SSH username\s*compiler\.grace-hopper\s*Local build · Small · Created/
		);
		const reach = page
			.locator('[data-slot="card"]')
			.filter({ has: page.getByRole('heading', { level: 2, name: 'Reach' }) });
		await expect(reach.getByRole('figure')).toContainText('192.168.2.241');
		await expect(reach.getByRole('list', { name: 'Ports' }).getByRole('listitem')).toHaveText([
			'8080/tcp'
		]);
		await expect(reach.getByRole('button')).toHaveCount(1);
		await expect(page.getByRole('heading', { level: 2 })).toHaveText([
			'Reach',
			'What it runs on',
			'Recent events'
		]);
		await look(page, 'admin-sandbox');
	});

	test('sandbox details, asleep without events', async ({ page }) => {
		await answer(page, '/api/admin/sandboxes/ada/scratch', sleeping);
		await page.goto('/admin/sandboxes/ada/scratch');
		await page.getByText('No recent events').waitFor();
		await look(page, 'admin-sandbox-asleep');
	});

	test('sandbox details, loading, missing and failed', async ({ page }) => {
		const path = '/api/admin/sandboxes/ada/scratch';
		await page.route(path, () => {});
		await page.goto('/admin/sandboxes/ada/scratch');
		await page.getByRole('status', { name: 'Loading the sandbox' }).waitFor();
		await look(page, 'admin-sandbox-loading');

		await page.unrouteAll();
		await answer(page, path, { error: 'sandbox scratch.ada not found' }, 404);
		await page.reload();
		await page.getByText('ada has no sandbox named scratch').waitFor();
		await look(page, 'admin-sandbox-missing');

		await page.unrouteAll();
		await answer(page, path, { error: 'internal error' }, 500);
		await page.reload();
		await page.getByText('Loading the sandbox failed').waitFor();
		await look(page, 'admin-sandbox-failed');
	});

	test('all sandboxes, failed', async ({ page }) => {
		await answer(page, '/api/admin/sandboxes', { error: 'internal error' }, 500);
		await page.goto('/admin/sandboxes');
		await page.getByRole('button', { name: 'Retry' }).waitFor();
		await look(page, 'admin-sandboxes-failed');
	});
});

function user(
	handle: string,
	role: User['role'],
	status: User['status'],
	email: string | null,
	age: number,
	provider: string
): User {
	return {
		id: crypto.randomUUID(),
		handle,
		email,
		picture: null,
		role,
		status,
		createdAt: days(age),
		provider,
		subject: handle,
		allowance: null,
		hostnameTemplates: null
	};
}

function sharedEntry(
	entry: Pick<SharedEntry, 'target' | 'shared' | 'value'> & Partial<SharedEntry>
): SharedEntry {
	return {
		id: crypto.randomUUID(),
		kind: 'variable',
		secret: false,
		template: false,
		executable: false,
		applyToNew: true,
		createdAt: entry.value.setAt,
		references: [],
		attached: 0,
		shadowedBy: [],
		...entry
	};
}

function sandbox(
	owner: string,
	name: string,
	image: string,
	size: string,
	isDefault: boolean,
	status: SandboxStatus,
	age: number
): OwnedSandbox {
	return {
		owner: { handle: owner, picture: null },
		name,
		image,
		size,
		isDefault,
		ssh: { username: `${name}.${owner}`, host: 'corral.example.com', port: 2222 },
		createdAt: days(age),
		staleSetup: false,
		deleteAt: null,
		repository: null,
		reach: null,
		exposures: { ports: [], privateAddress: null, needsRestart: false },
		...status
	};
}
