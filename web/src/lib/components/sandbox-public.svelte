<script lang="ts">
	import ChevronDownIcon from '@lucide/svelte/icons/chevron-down';
	import PlusIcon from '@lucide/svelte/icons/plus';
	import { toast } from 'svelte-sonner';
	import { failureMessage } from '#lib/api/client.js';
	import type {
		Audience,
		AudienceChange,
		ExposedPort,
		PublicOffer,
		Sandbox,
		Share
	} from '#lib/api/generated/index.js';
	import { sandboxes } from '#lib/api/sandboxes.js';
	import ConfirmDialog from '#lib/components/confirm-dialog.svelte';
	import CopyButton from '#lib/components/copy-button.svelte';
	import ExposeDialog from '#lib/components/expose-dialog.svelte';
	import ShareDialog from '#lib/components/share-dialog.svelte';
	import { Badge, badgeVariants } from '#lib/components/ui/badge/index.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import * as DropdownMenu from '#lib/components/ui/dropdown-menu/index.js';
	import { OPEN_TO, audienceLabel, exposedAt, portLabel } from '#lib/sandbox.js';

	const WARP_DOCS =
		'https://developers.cloudflare.com/cloudflare-one/team-and-resources/devices/cloudflare-one-client/';

	let {
		sandbox,
		offer,
		email,
		onchanged
	}: {
		sandbox: Sandbox;
		offer: PublicOffer;
		/** The member's email address, which "Only me" and People need. */
		email: string | null;
		onchanged: () => Promise<void>;
	} = $props();

	let exposing = $state(false);
	let unexposing = $state(false);
	let sharing = $state(false);
	let chosen = $state<ExposedPort | null>(null);
	/** The label of the port whose audience is being changed. */
	let changing = $state<string | null>(null);
	/** Corral's refusal of the last change from a row's menu, shown beside that row. */
	let refused = $state<{ label: string; error: string } | null>(null);

	const exposures = $derived(sandbox.exposures);
	const ports = $derived(exposures.ports);
	const chosenLabel = $derived(chosen ? portLabel(chosen.port) : '');
	const chosenAt = $derived(chosen && exposedAt(chosen, exposures.privateAddress));

	const summary = $derived.by(() => {
		if (!offer.offered) {
			return 'This Corral no longer exposes new ports. These stay until you unexpose them.';
		}
		if (ports.length > 0) {
			return 'The ports it exposes outside the home network.';
		}
		return 'Nothing is exposed outside the home network. Expose a port at a public hostname, or on the private network for devices running WARP.';
	});

	function ask(exposed: ExposedPort) {
		chosen = exposed;
		unexposing = true;
	}

	async function unexpose() {
		if (!chosen) {
			return;
		}
		try {
			await sandboxes.unexpose(sandbox.name, chosen.port);
			toast.success(`Unexposed ${chosenLabel}`);
		} finally {
			await onchanged();
		}
	}

	async function setAudience(exposed: ExposedPort, change: AudienceChange) {
		try {
			await sandboxes.setAudience(sandbox.name, exposed.port, change);
			toast.success(`${portLabel(exposed.port)} is now open to ${OPEN_TO[change.audience]}`);
		} finally {
			await onchanged();
		}
	}

	async function choose(exposed: ExposedPort, audience: Exclude<Audience, 'people'>) {
		if (audience === exposed.audience && !exposed.audiencePending) {
			return;
		}
		const label = portLabel(exposed.port);
		refused = null;
		changing = label;
		try {
			await setAudience(exposed, { audience });
		} catch (failure) {
			refused = { label, error: failureMessage(failure) };
		} finally {
			changing = null;
		}
	}

	function askShare(exposed: ExposedPort) {
		chosen = exposed;
		refused = null;
		sharing = true;
	}

	async function share(shared: Share) {
		if (chosen) {
			await setAudience(chosen, { audience: 'people', share: shared });
		}
	}
</script>

<div role="group" aria-labelledby="reach-public" class="grid gap-4">
	<div class="grid gap-1">
		<p id="reach-public" class="font-medium">Public</p>
		<p class="text-muted-foreground">{summary}</p>
	</div>
	{#if exposures.needsRestart}
		<div class="grid gap-1 text-sm">
			<p class="font-medium">Restart to apply</p>
			<p class="text-muted-foreground">
				This sandbox started before public reach was turned on. Restart it, and what you expose
				answers.
			</p>
		</div>
	{/if}
	{#if ports.length > 0}
		<ul class="grid gap-2" aria-labelledby="reach-public">
			{#each ports as exposed (portLabel(exposed.port))}
				{@const label = portLabel(exposed.port)}
				{@const at = exposedAt(exposed, exposures.privateAddress)}
				<li class="flex flex-wrap items-center gap-x-3 gap-y-2 rounded-md border px-3 py-2">
					<div class="flex min-w-0 flex-1 basis-56 items-center gap-1">
						{#if exposed.hostname && at}
							<a class="min-w-0 font-mono text-sm break-all underline underline-offset-4" href={at}>
								{at}
							</a>
						{:else if at}
							<span class="min-w-0 font-mono text-sm break-all">{at}</span>
						{:else}
							<span class="text-sm">Private address pending</span>
						{/if}
						{#if at}
							<CopyButton text={at} label={at} />
						{/if}
					</div>
					<div class="flex flex-wrap items-center gap-1.5">
						<Badge variant="outline" class="font-mono">{label}</Badge>
						{#if exposed.audience && !exposed.removing}
							{@render audienceMenu(exposed, exposed.audience, label)}
						{:else}
							<Badge variant="secondary">
								{exposed.audience ? audienceLabel(exposed.audience, exposed) : 'Through WARP'}
							</Badge>
						{/if}
						{#if exposed.removing}
							<span class="text-xs text-muted-foreground">Being removed</span>
						{:else if exposed.pending}
							<span class="text-xs text-muted-foreground">Being set up</span>
						{/if}
					</div>
					<Button
						variant="ghost"
						size="sm"
						class="ml-auto"
						aria-label="Unexpose {label}"
						onclick={() => ask(exposed)}
					>
						Unexpose
					</Button>
					{#if refused?.label === label}
						<p role="alert" class="basis-full text-sm text-destructive first-letter:uppercase">
							{refused.error}
						</p>
					{/if}
				</li>
			{/each}
		</ul>
	{/if}
	{#if ports.some((exposed) => exposed.kind === 'private')}
		<p class="text-sm text-muted-foreground">
			Its private address answers only to devices running WARP with the team name your admin gives
			you. <a class="underline underline-offset-4" href={WARP_DOCS}>Set up WARP</a>
		</p>
	{/if}
	{#if sandbox.state === 'sleeping' && ports.length > 0}
		<p class="text-sm text-muted-foreground">Asleep, it does not answer at these names.</p>
	{/if}
	{#if offer.offered}
		<div>
			<Button variant="outline" onclick={() => (exposing = true)}>
				<PlusIcon />
				Expose a port
			</Button>
		</div>
	{/if}
</div>

{#snippet audienceMenu(exposed: ExposedPort, audience: Audience, label: string)}
	<DropdownMenu.Root>
		<DropdownMenu.Trigger
			class={badgeVariants({
				variant: 'secondary',
				class: 'hover:bg-secondary/80 disabled:opacity-50'
			})}
			disabled={changing === label}
		>
			<span class="sr-only">Who may open {label}:</span>
			{audienceLabel(audience, exposed)}
			<ChevronDownIcon data-icon="inline-end" />
		</DropdownMenu.Trigger>
		<DropdownMenu.Content>
			<DropdownMenu.RadioGroup bind:value={() => audience, () => {}}>
				<DropdownMenu.RadioItem
					value="only-me"
					closeOnSelect
					disabled={!email}
					onSelect={() => choose(exposed, 'only-me')}
				>
					Only me
				</DropdownMenu.RadioItem>
				<DropdownMenu.RadioItem
					value="people"
					closeOnSelect
					disabled={!email}
					onSelect={() => askShare(exposed)}
				>
					People…
				</DropdownMenu.RadioItem>
				<DropdownMenu.RadioItem
					value="anyone"
					closeOnSelect
					onSelect={() => choose(exposed, 'anyone')}
				>
					Anyone
				</DropdownMenu.RadioItem>
			</DropdownMenu.RadioGroup>
			{#if !email}
				<DropdownMenu.Separator />
				<p class="px-1.5 py-1 text-xs text-muted-foreground">
					Only me and People need an email address on your account; this one has none.
				</p>
			{/if}
		</DropdownMenu.Content>
	</DropdownMenu.Root>
{/snippet}

<ExposeDialog bind:open={exposing} name={sandbox.name} {email} onexposed={onchanged} />

<ShareDialog
	bind:open={sharing}
	label={chosenLabel}
	at={chosenAt ?? ''}
	share={chosen?.share ?? null}
	{email}
	onshare={share}
/>

<ConfirmDialog
	bind:open={unexposing}
	title="Unexpose {chosenLabel}?"
	action="Unexpose"
	onconfirm={unexpose}
>
	<p>
		{chosenLabel} no longer answers at {chosenAt ?? 'its private address'}. Nothing in the sandbox
		changes, and you can expose it again.
	</p>
</ConfirmDialog>
