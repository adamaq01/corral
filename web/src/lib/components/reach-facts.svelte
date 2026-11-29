<script lang="ts">
	import type { Reach, SandboxStatus } from '#lib/api/generated/index.js';
	import CopySnippet from '#lib/components/copy-snippet.svelte';
	import { Badge } from '#lib/components/ui/badge/index.js';
	import { portLabel } from '#lib/sandbox.js';

	let { reach, state }: { reach: Reach; state: SandboxStatus['state'] } = $props();

	const inForce = $derived(reach.ports.length > 0);
	const ports = $derived(inForce ? reach.ports : (reach.requested ?? []));
</script>

{#if reach.address}
	<CopySnippet label="Address" text={reach.address} />
{:else}
	<p class="text-sm font-medium">Address pending</p>
{/if}
<div class="grid gap-1.5">
	<p class="text-sm font-medium" aria-hidden="true">Ports</p>
	<ul class="flex flex-wrap gap-1.5" aria-label="Ports">
		{#each ports as port (portLabel(port))}
			<li><Badge variant="outline" class="font-mono">{portLabel(port)}</Badge></li>
		{/each}
	</ul>
</div>
{#if state === 'sleeping' && inForce}
	<p class="text-sm text-muted-foreground">Asleep, it does not answer on this address.</p>
{/if}
