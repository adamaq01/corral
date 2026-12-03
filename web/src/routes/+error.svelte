<script lang="ts">
	import CircleAlertIcon from '@lucide/svelte/icons/circle-alert';
	import SearchXIcon from '@lucide/svelte/icons/search-x';
	import { invalidateAll } from '$app/navigation';
	import { page } from '$app/state';
	import BrandMark from '#lib/components/brand-mark.svelte';
	import { Button } from '#lib/components/ui/button/index.js';
	import * as Empty from '#lib/components/ui/empty/index.js';
	import { Spinner } from '#lib/components/ui/spinner/index.js';

	/** The waits before each retry of a load the network lost, after which only Retry is left. */
	const RETRY_GAPS_MS = [1000, 2000, 4000];

	const missing = $derived(page.status === 404);
	const href = $derived(page.url.href);
	// SvelteKit keeps this page mounted across failed retries and failed navigations alike.
	let retried = $state({ href: '', times: 0 });
	const retries = $derived(retried.href === href ? retried.times : 0);
	const retrying = $derived(page.error?.unreachable === true && retries < RETRY_GAPS_MS.length);
	const heading = $derived(
		missing
			? 'There is no such page'
			: retrying
				? 'Trying this page again'
				: 'Corral could not load this page'
	);

	$effect(() => {
		if (!retrying) {
			return;
		}
		const next = { href, times: retries + 1 };
		const timer = setTimeout(async () => {
			await invalidateAll();
			retried = next;
		}, RETRY_GAPS_MS[retries]);
		return () => clearTimeout(timer);
	});
</script>

<svelte:head>
	<title>{missing ? 'Not found' : 'Something went wrong'} · Corral</title>
</svelte:head>

<main class="flex min-h-svh flex-col items-center justify-center gap-6 bg-muted p-4 md:p-10">
	<a href="/sandboxes" class="flex items-center gap-2 text-lg font-semibold">
		<BrandMark />
		Corral
	</a>
	<Empty.Root class="w-full max-w-md flex-none border-solid bg-background">
		<Empty.Header>
			<Empty.Media variant="icon">
				{#if missing}
					<SearchXIcon />
				{:else if retrying}
					<Spinner />
				{:else}
					<CircleAlertIcon />
				{/if}
			</Empty.Media>
			<h1 class="text-base font-medium tracking-tight">{heading}</h1>
			<Empty.Description class="first-letter:uppercase">
				{missing ? 'The link may be out of date.' : page.error?.message}
			</Empty.Description>
		</Empty.Header>
		<Empty.Content class="flex-row flex-wrap justify-center">
			{#if !missing && !retrying}
				<Button onclick={() => location.reload()}>Retry</Button>
			{/if}
			<Button href="/sandboxes" variant={missing ? 'default' : 'outline'}>Go to Sandboxes</Button>
		</Empty.Content>
	</Empty.Root>
</main>
