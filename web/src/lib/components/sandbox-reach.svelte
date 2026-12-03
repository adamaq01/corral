<script lang="ts">
	import PencilIcon from '@lucide/svelte/icons/pencil';
	import PlusIcon from '@lucide/svelte/icons/plus';
	import XIcon from '@lucide/svelte/icons/x';
	import { toast } from 'svelte-sonner';
	import type { PublicOffer, ReachOffer, Sandbox } from '#lib/api/generated/index.js';
	import { sandboxes } from '#lib/api/sandboxes.js';
	import ConfirmDialog from '#lib/components/confirm-dialog.svelte';
	import ReachDialog from '#lib/components/reach-dialog.svelte';
	import ReachFacts from '#lib/components/reach-facts.svelte';
	import SandboxPublic from '#lib/components/sandbox-public.svelte';
	import { Button } from '#lib/components/ui/button/index.js';
	import * as Card from '#lib/components/ui/card/index.js';
	import { Separator } from '#lib/components/ui/separator/index.js';

	let {
		sandbox,
		offer,
		publicOffer,
		email,
		onchanged
	}: {
		sandbox: Sandbox;
		offer: ReachOffer;
		publicOffer: PublicOffer;
		/** The member's email address, which "Only me" and People need. */
		email: string | null;
		onchanged: () => Promise<void>;
	} = $props();

	let asking = $state(false);
	let removing = $state(false);

	const reach = $derived(sandbox.reach);
	const inForce = $derived((reach?.ports.length ?? 0) > 0);
	const homeShown = $derived(offer.offered || inForce);
	const publicShown = $derived(publicOffer.offered || sandbox.exposures.ports.length > 0);

	const summary = $derived.by(() => {
		if (!homeShown) {
			return 'Not offered on this Corral.';
		}
		return reach
			? 'Its address on the home network, and the ports it answers on there.'
			: 'No address on the home network. Ask for one and the ports it listens on; it applies at the next start.';
	});

	const change = $derived.by(() => {
		if (!reach || !homeShown) {
			return null;
		}
		if (!offer.offered) {
			return 'Reach is no longer offered on this Corral; the address goes at the next start.';
		}
		if (!reach.requested) {
			return 'You removed the reach; it goes at the next start.';
		}
		if (reach.stale) {
			return 'Restart to apply the ports you changed.';
		}
		return inForce ? null : 'It applies at the next start.';
	});

	async function remove() {
		await sandboxes.clearReach(sandbox.name);
		toast.success('Removed the reach; it goes at the next start');
		await onchanged();
	}
</script>

{#if !homeShown && !publicShown}
	<p class="text-sm text-muted-foreground">Reach is not offered on this Corral.</p>
{:else}
	<Card.Root>
		<Card.Header>
			<Card.Title>Reach</Card.Title>
		</Card.Header>
		<Card.Content class="grid grid-cols-1 gap-6">
			<div role="group" aria-labelledby="reach-home" class="grid gap-4">
				<div class="grid gap-1">
					<p id="reach-home" class="font-medium">Home network</p>
					<p class="text-muted-foreground">{summary}</p>
				</div>
				{#if reach && homeShown}
					<ReachFacts {reach} state={sandbox.state} />
					{#if change}
						<p class="text-sm text-muted-foreground">{change}</p>
					{/if}
				{/if}
				{#if offer.offered}
					<div class="flex flex-wrap gap-2">
						{#if reach?.requested}
							<Button variant="outline" onclick={() => (asking = true)}>
								<PencilIcon />
								Change ports
							</Button>
							<Button variant="outline" onclick={() => (removing = true)}>
								<XIcon />
								Remove reach
							</Button>
						{:else}
							<Button variant="outline" onclick={() => (asking = true)}>
								<PlusIcon />
								Ask for reach
							</Button>
						{/if}
					</div>
				{/if}
			</div>
			{#if publicShown}
				<Separator />
				<SandboxPublic {sandbox} offer={publicOffer} {email} {onchanged} />
			{/if}
		</Card.Content>
	</Card.Root>

	<ReachDialog
		bind:open={asking}
		name={sandbox.name}
		{offer}
		requested={reach?.requested ?? null}
		onsaved={onchanged}
	/>

	<ConfirmDialog
		bind:open={removing}
		title="Remove the reach of {sandbox.name}?"
		action="Remove reach"
		onconfirm={remove}
	>
		<p>
			Its address and ports go at its next start. Nothing in the sandbox is lost, and you can ask
			for reach again.
		</p>
	</ConfirmDialog>
{/if}
