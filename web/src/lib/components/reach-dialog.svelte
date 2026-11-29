<script lang="ts">
	import { untrack } from 'svelte';
	import { toast } from 'svelte-sonner';
	import type { Port, ReachOffer } from '#lib/api/generated/index.js';
	import { sandboxes } from '#lib/api/sandboxes.js';
	import FormDialog from '#lib/components/form-dialog.svelte';
	import ReachPorts from '#lib/components/reach-ports.svelte';
	import { chosenPorts, portLabel } from '#lib/sandbox.js';

	let {
		open = $bindable(),
		name,
		offer,
		requested,
		onsaved
	}: {
		open: boolean;
		name: string;
		offer: ReachOffer;
		requested: Port[] | null;
		onsaved: () => Promise<void>;
	} = $props();

	let title = $state('');
	let text = $state('');
	let checked = $state<string[]>([]);

	$effect(() => {
		if (open) {
			untrack(() => {
				const labels = (requested ?? []).map(portLabel);
				title = requested ? 'Change ports' : 'Ask for reach';
				text = labels.join(' ');
				checked = labels;
			});
		}
	});

	const chosen = $derived(chosenPorts(offer.ports, text, checked));

	async function save() {
		await sandboxes.setReach(name, { ports: chosen ?? [] });
		toast.success('Saved the reach; restart to apply it');
		await onsaved();
	}
</script>

<FormDialog
	bind:open
	{title}
	description="Corral gives {name} the address, and the home network reaches it there on the ports you choose from its next start."
	submit="Save reach"
	pendingLabel="Saving…"
	ready={(chosen?.length ?? 0) > 0}
	onsubmit={save}
>
	<ReachPorts offered={offer.ports} bind:text bind:checked />
</FormDialog>
