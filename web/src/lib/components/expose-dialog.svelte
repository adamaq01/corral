<script lang="ts">
	import { untrack } from 'svelte';
	import { toast } from 'svelte-sonner';
	import type {
		Audience,
		ExposeChange,
		ExposureKind,
		Port,
		PublicOffer
	} from '#lib/api/generated/index.js';
	import { sandboxes } from '#lib/api/sandboxes.js';
	import FormDialog from '#lib/components/form-dialog.svelte';
	import ReachPorts from '#lib/components/reach-ports.svelte';
	import * as Field from '#lib/components/ui/field/index.js';
	import * as RadioGroup from '#lib/components/ui/radio-group/index.js';
	import { Switch } from '#lib/components/ui/switch/index.js';
	import {
		AUDIENCES,
		EXPOSED_PORT_RULES,
		exposedAt,
		exposedPort,
		portLabel
	} from '#lib/sandbox.js';

	let {
		open = $bindable(),
		name,
		offer,
		email,
		onexposed
	}: {
		open: boolean;
		name: string;
		offer: PublicOffer;
		/** The member's email address, which "Only me" needs. */
		email: string | null;
		/** Runs once Corral answers, whether it exposed the port or refused. */
		onexposed: () => Promise<void>;
	} = $props();

	let text = $state('');
	let kind = $state<ExposureKind>('hostname');
	let https = $state(false);
	let insecure = $state(false);
	let audience = $state<Audience>('only-me');

	$effect(() => {
		if (open) {
			untrack(() => {
				text = '';
				kind = 'hostname';
				https = false;
				insecure = false;
				audience = 'only-me';
			});
		}
	});

	const port = $derived(exposedPort(text, kind));
	const needsEmail = $derived(kind === 'hostname' && audience === 'only-me' && !email);

	const kinds: { kind: ExposureKind; label: string; hint: string }[] = [
		{
			kind: 'hostname',
			label: 'As a public hostname',
			hint: 'At a name Corral gives it, which browsers open over HTTPS.'
		},
		{
			kind: 'private',
			label: 'On the private network',
			hint: 'At its private address, over TCP or UDP, for devices running WARP.'
		}
	];

	const audiences = $derived<{ audience: Audience; hint: string }[]>([
		{
			audience: 'only-me',
			hint: email
				? `You alone, signed in as ${email}.`
				: 'Needs an email address on your account; this one has none.'
		},
		{ audience: 'anyone', hint: 'Anyone with the address, without signing in.' }
	]);

	function change(chosen: Port): ExposeChange {
		if (kind === 'private') {
			return { port: chosen, kind };
		}
		const origin = https ? 'https' : 'http';
		return { port: chosen, kind, origin, insecure: https && insecure, audience };
	}

	async function expose() {
		if (!port) {
			return false;
		}
		const label = portLabel(port);
		try {
			const { exposures } = await sandboxes.expose(name, change(port));
			const exposed = exposures.ports.find((listed) => portLabel(listed.port) === label);
			const at = exposed && exposedAt(exposed, exposures.privateAddress);
			const through = kind === 'private' ? ', through WARP' : '';
			toast.success(at ? `Exposed ${label} at ${at}${through}` : `Exposed ${label}`);
		} finally {
			await onexposed();
		}
	}
</script>

<FormDialog
	bind:open
	title="Expose a port"
	description="{name} answers on it outside the home network, through its tunnel."
	submit="Expose"
	pendingLabel="Exposing…"
	ready={port !== null && !needsEmail}
	onsubmit={expose}
>
	<ReachPorts
		offered="any"
		bind:text
		one={{ rule: EXPOSED_PORT_RULES[kind], port: (typed) => exposedPort(typed, kind) }}
	/>
	{#if offer.privateNetwork}
		<Field.Set>
			<Field.Legend variant="label">Expose it</Field.Legend>
			<RadioGroup.Root bind:value={kind} class="grid gap-3">
				{#each kinds as choice (choice.kind)}
					<Field.Field orientation="horizontal">
						<RadioGroup.Item
							value={choice.kind}
							id="expose-{choice.kind}"
							aria-describedby="expose-{choice.kind}-hint"
						/>
						<Field.Content>
							<Field.Label for="expose-{choice.kind}">{choice.label}</Field.Label>
							<Field.Description id="expose-{choice.kind}-hint">{choice.hint}</Field.Description>
						</Field.Content>
					</Field.Field>
				{/each}
			</RadioGroup.Root>
		</Field.Set>
	{/if}
	{#if kind === 'hostname'}
		<Field.Field orientation="horizontal">
			<Switch id="expose-https" bind:checked={https} aria-describedby="expose-https-hint" />
			<Field.Content>
				<Field.Label for="expose-https">HTTPS origin</Field.Label>
				<Field.Description id="expose-https-hint">
					The port speaks HTTPS rather than plain HTTP.
				</Field.Description>
			</Field.Content>
		</Field.Field>
		{#if https}
			<Field.Field orientation="horizontal" class="ps-11">
				<Switch
					id="expose-insecure"
					bind:checked={insecure}
					aria-describedby="expose-insecure-hint"
				/>
				<Field.Content>
					<Field.Label for="expose-insecure">Its certificate is self-signed</Field.Label>
					<Field.Description id="expose-insecure-hint">
						The tunnel takes it without checking it.
					</Field.Description>
				</Field.Content>
			</Field.Field>
		{/if}
		<Field.Set>
			<Field.Legend variant="label">Who may open it</Field.Legend>
			<RadioGroup.Root bind:value={audience} class="grid gap-3">
				{#each audiences as choice (choice.audience)}
					<Field.Field orientation="horizontal">
						<RadioGroup.Item
							value={choice.audience}
							id="expose-{choice.audience}"
							aria-describedby="expose-{choice.audience}-hint"
						/>
						<Field.Content>
							<Field.Label for="expose-{choice.audience}">{AUDIENCES[choice.audience]}</Field.Label>
							<Field.Description id="expose-{choice.audience}-hint">
								{choice.hint}
							</Field.Description>
						</Field.Content>
					</Field.Field>
				{/each}
			</RadioGroup.Root>
		</Field.Set>
	{/if}
</FormDialog>
