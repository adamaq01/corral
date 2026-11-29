import type {
	HostnameTemplatesChange,
	LocalAccount,
	PublicSettings,
	User
} from '../src/lib/api/generated/index.js';
import { expect, previewing, test } from './fixtures';

test.describe('an admin', () => {
	test.use({ role: 'admin' });

	test('sees a local account on the user who signs in with it, whatever their handle', async ({
		page
	}) => {
		const user: User = {
			id: '0b9c6f0e-1f3e-4a4e-9a52-6a1c0f1d2e3f',
			handle: 'adam-2',
			email: null,
			picture: null,
			role: 'member',
			status: 'active',
			createdAt: '2026-11-02T09:30:00Z',
			provider: 'local',
			subject: 'adam',
			allowance: null,
			hostnameTemplates: null
		};
		const account: LocalAccount = {
			username: 'adam',
			role: 'member',
			createdAt: '2026-11-01T09:30:00Z',
			yours: false
		};
		await page.route('**/api/admin/users', (route) => route.fulfill({ json: [user] }));
		await page.route('**/auth/local/accounts', (route) => route.fulfill({ json: [account] }));
		await page.goto('/admin/people');

		const people = page.getByRole('table', { name: 'People' });
		await expect(people.getByRole('row', { name: /adam/ })).toHaveCount(1);
		await expect(people).not.toContainText('Not signed in yet');
		await people.getByRole('button', { name: 'Actions for adam-2' }).click();
		const menu = page.getByRole('menu');
		await expect(menu.getByRole('menuitem', { name: 'Reset password' })).toBeVisible();
		await expect(menu.getByRole('menuitem', { name: 'Delete user' })).toBeVisible();
		await expect(menu.getByRole('menuitem', { name: 'Delete account' })).toHaveCount(0);
	});

	test('gives a member their own hostname templates, then the defaults again', async ({ page }) => {
		const own = '{{ sandbox }}-{{ user }}.{{ domain }}';
		let kim = member;
		const sent: HostnameTemplatesChange[] = [];
		await page.route('**/api/admin/users', (route) => route.fulfill({ json: [kim] }));
		await page.route('**/auth/local/accounts', (route) => route.fulfill({ json: [] }));
		await page.route('**/api/admin/settings/public', (route) => route.fulfill({ json: settings }));
		await page.route(`**/api/admin/users/${kim.id}/hostname-templates`, async (route) => {
			const change: HostnameTemplatesChange = route.request().postDataJSON();
			sent.push(change);
			kim = { ...kim, hostnameTemplates: change.templates };
			await route.fulfill({ json: kim });
		});
		await page.goto('/admin/people');
		const dialog = page.getByRole('dialog', { name: 'Hostname templates for kim' });
		const templates = dialog.getByRole('group', { name: 'Hostname templates' });
		const values = () =>
			templates
				.getByRole('textbox')
				.evaluateAll((inputs) => inputs.map((input) => (input as HTMLInputElement).value));
		const open = async () => {
			await page
				.getByRole('table', { name: 'People' })
				.getByRole('button', { name: 'Actions for kim' })
				.click();
			await page.getByRole('menuitem', { name: 'Hostname templates…' }).click();
		};

		await open();
		await expect(dialog.getByRole('radio', { name: 'Use the defaults' })).toBeChecked();
		expect(await values()).toEqual(defaults);
		await templates.getByLabel('Template 1', { exact: true }).fill(own);
		await expect(dialog.getByRole('radio', { name: 'Use their own' })).toBeChecked();
		await templates.getByRole('button', { name: 'Remove template 2' }).click();
		await expect(templates.getByRole('button', { name: 'Remove template 1' })).toBeDisabled();
		await dialog.getByRole('button', { name: 'Save templates' }).click();
		await expect(dialog).toBeHidden();
		await expect(page.getByText('kim has their own hostname templates')).toBeVisible();

		await open();
		await expect(dialog.getByRole('radio', { name: 'Use their own' })).toBeChecked();
		expect(await values()).toEqual([own]);
		await dialog.getByRole('radio', { name: 'Use the defaults' }).click();
		expect(await values()).toEqual(defaults);
		await dialog.getByRole('button', { name: 'Save templates' }).click();
		await expect(dialog).toBeHidden();
		await expect(page.getByText('kim uses the default hostname templates again')).toBeVisible();

		expect(sent).toEqual([{ templates: [own] }, { templates: null }]);
	});

	test('shows under each template the hostname it gives the member, or the sentence refusing it', async ({
		page
	}) => {
		const refusal = 'template 1: unknown name "prot"';
		await page.route('**/api/admin/users', (route) => route.fulfill({ json: [member] }));
		await page.route('**/auth/local/accounts', (route) => route.fulfill({ json: [] }));
		await page.route('**/api/admin/settings/public', (route) => route.fulfill({ json: settings }));
		const asked = await previewing(page, {
			[defaults[0]]: 'kim.corral.example',
			[defaults[1]]: 'q4m8x2k7w9t3r6z1-kim.corral.example',
			'{{ prot }}.{{ domain }}': { refusal }
		});
		await page.goto('/admin/people');
		await page
			.getByRole('table', { name: 'People' })
			.getByRole('button', { name: 'Actions for kim' })
			.click();
		await page.getByRole('menuitem', { name: 'Hostname templates…' }).click();
		const templates = page
			.getByRole('dialog', { name: 'Hostname templates for kim' })
			.getByRole('group', { name: 'Hostname templates' });
		const first = templates.getByLabel('Template 1', { exact: true });

		await expect(templates.getByRole('listitem')).toHaveText([
			'→ kim.corral.example',
			'→ q4m8x2k7w9t3r6z1-kim.corral.example'
		]);
		await expect(first).toHaveAccessibleDescription('kim.corral.example');
		await first.fill('{{ prot }}');
		await first.fill('{{ prot }}.{{ domain }}');
		await expect(templates.getByRole('listitem')).toHaveText([
			refusal,
			'→ q4m8x2k7w9t3r6z1-kim.corral.example'
		]);
		await expect(first).toHaveAccessibleDescription(refusal);
		expect(asked).toEqual([
			{ templates: defaults, user: 'kim' },
			{ templates: ['{{ prot }}.{{ domain }}', defaults[1]], user: 'kim' }
		]);
	});
});

const defaults = ['{{ user }}.{{ domain }}', '{{ random(16) }}-{{ user }}.{{ domain }}'];

const member: User = {
	id: '5d1e2c3b-4a59-4f6e-8d7c-9b0a1f2e3d4c',
	handle: 'kim',
	email: 'kim@example.com',
	picture: null,
	role: 'member',
	status: 'active',
	createdAt: '2026-11-02T09:30:00Z',
	provider: 'local',
	subject: 'kim',
	allowance: null,
	hostnameTemplates: null
};

const settings: PublicSettings = {
	tunnelAvailable: true,
	enabled: { value: true, source: 'database' },
	maxPerMember: { value: 4, source: 'database' },
	templates: { value: defaults, source: 'database' }
};
