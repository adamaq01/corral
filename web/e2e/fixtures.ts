import { readdirSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { setTimeout as sleep } from 'node:timers/promises';
import { expect, test as base, type APIRequestContext, type Page } from '@playwright/test';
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

/**
 * Makes a local account of `role` through `admin`, a context signed in as an admin, first deleting
 * any account of that username with its user and all they own, so a test run again starts clean,
 * and waits for the network to settle after any sandboxes the deletion removed.
 */
export async function freshAccount(admin: APIRequestContext, account: Account, role: Role) {
	const deleted = await admin.delete(
		`/auth/local/accounts/${encodeURIComponent(account.username)}`
	);
	expect([204, 404], await deleted.text()).toContain(deleted.status());
	const created = await admin.post('/auth/local/accounts', { data: { ...account, role } });
	expect(created.ok(), await created.text()).toBe(true);
	await networkSettled();
}

/**
 * Waits until the host's network interfaces have settled after a sandbox started or went away.
 * Chromium fails the loads in flight when they change, both as Docker adds or removes a sandbox's
 * interface and a second or two after it adds one, when the IPv6 address the interface got leaves
 * duplicate address detection.
 */
export async function networkSettled() {
	const quietMs = 500;
	const deadline = Date.now() + 20_000;
	let last = interfaces();
	let changedAt = Date.now();
	while (last && (last.tentative || Date.now() - changedAt < quietMs)) {
		if (Date.now() > deadline) {
			throw new Error(`the host's network interfaces kept changing for 20s:\n${last.listing}`);
		}
		await sleep(50);
		const now = interfaces();
		if (now?.listing !== last.listing) {
			last = now;
			changedAt = Date.now();
		}
	}
}

/**
 * The host's interfaces and IPv6 addresses, and whether any address is still tentative, or null
 * on a host that lists none, such as macOS, where Docker's interfaces stay inside its VM.
 */
function interfaces(): { listing: string; tentative: boolean } | null {
	let links: string[];
	try {
		links = readdirSync('/sys/class/net');
	} catch {
		return null;
	}
	let addresses = '';
	try {
		addresses = readFileSync('/proc/net/if_inet6', 'utf8');
	} catch {
		// IPv6 is off, so only the interfaces themselves change.
	}
	const IFA_F_TENTATIVE = 0x40;
	const tentative = addresses
		.split('\n')
		.some((line) => (Number.parseInt(line.trim().split(/\s+/)[4], 16) & IFA_F_TENTATIVE) !== 0);
	return { listing: `${links.sort().join(' ')}\n${addresses}`, tentative };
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

export type HarnessOptions = {
	role: Role | null;
	/** Clicks Retry each time Corral could not load a page, for loads Chromium dropped in flight. */
	retryLostLoads: boolean;
};

/**
 * Every test runs against corral-server, signed in as `role` when a test sets it, and fails on
 * any Content-Security-Policy violation.
 */
export const test = base.extend<HarnessOptions>({
	role: [null, { option: true }],
	retryLostLoads: [false, { option: true }],
	baseURL: async ({}, use) => use(process.env.CORRAL_E2E_URL),
	storageState: async ({ role }, use) => use(role ? session(role) : undefined),
	page: async ({ page, retryLostLoads }, use) => {
		const violations: string[] = [];
		page.on('console', (message) => {
			if (message.text().includes('Content Security Policy')) {
				violations.push(message.text());
			}
		});
		if (retryLostLoads) {
			await page.addLocatorHandler(
				page.getByRole('heading', { name: 'Corral could not load this page' }),
				() => page.getByRole('button', { name: 'Retry' }).click()
			);
		}
		await use(page);
		expect(violations).toEqual([]);
	}
});

export { expect };
