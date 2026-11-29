<script lang="ts">
	import type { Reach } from '#lib/api/generated/index.js';
	import { portLabel, shownPorts } from '#lib/sandbox.js';
	import { cn } from '#lib/utils.js';

	let {
		reach,
		pendingText,
		class: className
	}: { reach: Reach; pendingText: string; class?: string } = $props();

	const title = $derived(shownPorts(reach).map(portLabel).join(', '));
</script>

{#if reach.address}
	<span class={cn('font-mono', className)} {title}>{reach.address}</span>
{:else if reach.pending}
	<span class={className} {title}>{pendingText}</span>
{/if}
