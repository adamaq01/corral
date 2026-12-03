<script lang="ts">
	import { untrack } from 'svelte';
	import type { Share } from '#lib/api/generated/index.js';
	import FormDialog from '#lib/components/form-dialog.svelte';
	import ShareFields from '#lib/components/share-fields.svelte';
	import { sharedFrom, shareText } from '#lib/sandbox.js';

	let {
		open = $bindable(),
		label,
		at,
		share,
		email,
		onshare
	}: {
		open: boolean;
		/** The hostname's port, such as `8080/tcp`. */
		label: string;
		/** Where the hostname answers. */
		at: string;
		/** Who it is shared with now, which the fields start from. */
		share: Share | null;
		/** The member's email address, which a shared hostname always lets in. */
		email: string | null;
		/** Shares the hostname; the dialog shows Corral's refusal when it throws. */
		onshare: (share: Share) => Promise<void>;
	} = $props();

	let text = $state(shareText(null));

	$effect(() => {
		if (open) {
			untrack(() => {
				text = shareText(share);
			});
		}
	});

	const shared = $derived(sharedFrom(text));

	async function send() {
		if (!shared) {
			return false;
		}
		await onshare(shared);
	}
</script>

<FormDialog
	bind:open
	title="Share {label}"
	description="The people you name open {at} after signing in."
	submit="Share"
	pendingLabel="Sharing…"
	ready={shared !== null}
	onsubmit={send}
>
	<ShareFields bind:text {email} />
</FormDialog>
