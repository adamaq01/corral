import { join } from 'node:path';
import { expect, test as base, type Page } from '@playwright/test';
import type {
	HostnamePreview,
	HostnamePreviewRequest,
	HostnamePreviews
} from '../src/lib/api/generated/index.js';

export type Role = 'admin' | 'member';

export type Account = { username: string; password: string };

/** The local accounts `corral.ts` made, readable only inside a test. */
export function account(role: Role): Account {
	const accounts: Record<string, Account> = JSON.parse(process.env.CORRAL_E2E_ACCOUNTS ?? '{}');
	return accounts[role];
}

/** Where `corral.ts` keeps a signed-in session of each account. */
export function session(role: Role): string {
	return join(import.meta.dirname, '..', 'playwright', '.auth', `${role}.json`);
}

/** Fills in the sign-in page's password form. */
export async function signIn(page: Page, { username, password }: Account) {
	await page.getByLabel('Username').fill(username);
	await page.getByLabel('Password').fill(password);
	await page.getByRole('button', { name: 'Sign in' }).click();
}

/**
 * Answers each template preview from `answers`, a hostname or a refusal per template, and keeps
 * each request in the list it returns.
 */
export async function previewing(
	page: Page,
	answers: Record<string, string | { refusal: string }>
): Promise<HostnamePreviewRequest[]> {
	const asked: HostnamePreviewRequest[] = [];
	await page.route('**/api/admin/public/preview', async (route) => {
		const request: HostnamePreviewRequest = route.request().postDataJSON();
		asked.push(request);
		const previews = request.templates.map((template): HostnamePreview => {
			const answer = answers[template];
			return typeof answer === 'string'
				? { template, hostname: answer, refusal: null }
				: { template, hostname: null, refusal: answer.refusal };
		});
		await route.fulfill({ json: { previews } satisfies HostnamePreviews });
	});
	return asked;
}

/**
 * Every test runs against corral-server, signed in as `role` when a test sets it, and fails on
 * any Content-Security-Policy violation.
 */
export const test = base.extend<{ role: Role | null }>({
	role: [null, { option: true }],
	baseURL: async ({}, use) => use(process.env.CORRAL_E2E_URL),
	storageState: async ({ role }, use) => use(role ? session(role) : undefined),
	page: async ({ page }, use) => {
		const violations: string[] = [];
		page.on('console', (message) => {
			if (message.text().includes('Content Security Policy')) {
				violations.push(message.text());
			}
		});
		await use(page);
		expect(violations).toEqual([]);
	}
});

export { expect };
