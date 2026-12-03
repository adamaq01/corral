import type { Page, Route } from '@playwright/test';
import { expect, test } from './fixtures';

test.use({ role: 'member' });

/** Every text a heading or button of `page` shows, as each first appears, from the first paint on. */
async function shown(page: Page): Promise<Set<string>> {
	const texts = new Set<string>();
	await page.exposeFunction('reportShown', (text: string) => texts.add(text));
	await page.addInitScript(() => {
		const report = (window as unknown as { reportShown(text: string): void }).reportShown;
		const reported = new Set<string>();
		new MutationObserver(() => {
			for (const element of document.querySelectorAll('h1, button')) {
				const text = element.textContent?.trim() ?? '';
				if (!reported.has(text)) {
					reported.add(text);
					void report(text);
				}
			}
		}).observe(document, { childList: true, subtree: true, characterData: true });
	});
	return texts;
}

/** Aborts the first `times` requests `route` sees as the network would, and lets the rest through. */
function lose(times: number) {
	let seen = 0;
	const handler = (route: Route) => (seen++ < times ? route.abort('failed') : route.fallback());
	return { handler, seen: () => seen };
}

for (const [lost, url] of [
	['its signed-in user', '**/api/me'],
	['its code', /\/_app\/immutable\/nodes\/(?!0\.|1\.)/]
] as const) {
	test(`a page whose load of ${lost} the network lost once loads on its own, never offering Retry`, async ({
		page
	}) => {
		const texts = await shown(page);
		const losing = lose(1);
		await page.route(url, losing.handler);
		await page.goto('/sandboxes');
		await expect(page.getByRole('heading', { name: 'Sandboxes' })).toBeVisible();
		expect(losing.seen()).toBeGreaterThan(1);
		expect(texts).toContain('Trying this page again');
		expect(texts).not.toContain('Retry');
	});
}

test('a page the network keeps losing offers Retry after trying again a few times', async ({
	page
}) => {
	const losing = lose(Infinity);
	await page.route('**/api/me', losing.handler);
	await page.goto('/sandboxes');
	await expect(page.getByRole('heading', { name: 'Trying this page again' })).toBeVisible();
	await expect(page.getByRole('button', { name: 'Retry' })).toHaveCount(0);
	await expect(page.getByRole('heading', { name: 'Corral could not load this page' })).toBeVisible({
		timeout: 15_000
	});
	await expect(page.getByText('Corral cannot be reached')).toBeVisible();
	await expect(page.getByRole('button', { name: 'Retry' })).toBeVisible();
	expect(losing.seen()).toBeGreaterThan(2);
});

test('a page Corral answered with a failure offers Retry at once', async ({ page }) => {
	const texts = await shown(page);
	await page.route('**/api/me', (route) =>
		route.fulfill({ status: 500, json: { error: 'internal error' } })
	);
	await page.goto('/sandboxes');
	await expect(page.getByRole('button', { name: 'Retry' })).toBeVisible();
	await expect(page.getByText('internal error')).toBeVisible();
	expect(texts).not.toContain('Trying this page again');
});
