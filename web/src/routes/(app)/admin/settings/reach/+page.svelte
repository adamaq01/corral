<script lang="ts">
	import * as settings from '#lib/api/settings.js';
	import HostnameTemplates from '#lib/components/hostname-templates.svelte';
	import ListSkeleton from '#lib/components/list-skeleton.svelte';
	import LoadFailed from '#lib/components/load-failed.svelte';
	import ConfigBadge from '#lib/components/settings/config-badge.svelte';
	import SaveForm from '#lib/components/settings/save-form.svelte';
	import * as Card from '#lib/components/ui/card/index.js';
	import * as Field from '#lib/components/ui/field/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import * as RadioGroup from '#lib/components/ui/radio-group/index.js';
	import { Switch } from '#lib/components/ui/switch/index.js';
	import { SettingsForm } from '#lib/settings-form.svelte.js';
	import {
		ALLOWED_PORTS_RULE,
		POOL_HELP,
		POOL_PATTERN,
		allowedPorts,
		publicChange,
		publicView,
		reachChange,
		reachView,
		type AllowedPortsForm,
		type PublicView,
		type ReachView
	} from '#lib/settings.js';

	type View = { reach: ReachView; public: PublicView };

	const form: SettingsForm<View> = new SettingsForm(
		async () => {
			const [reach, exposing] = await Promise.all([settings.reach(), settings.publicSettings()]);
			return { reach: reachView(reach), public: publicView(exposing) };
		},
		async (view) => {
			const saved = form.loaded.value;
			if (changed(view.reach, saved?.reach)) {
				await settings.setReach(reachChange(view.reach));
			}
			if (changed(view.public, saved?.public)) {
				await settings.setPublicSettings(publicChange(view.public));
			}
		},
		'Saved the reach settings'
	);

	const changed = (edited: unknown, saved: unknown) =>
		JSON.stringify(edited) !== JSON.stringify(saved);

	const choices: { allow: AllowedPortsForm['allow']; label: string; hint: string }[] = [
		{ allow: 'any', label: 'Any port', hint: 'Members choose any TCP or UDP port but 22.' },
		{ allow: 'only', label: 'Only these', hint: 'Members choose from the ports listed here.' }
	];
</script>

{#if form.loaded.current.state === 'failed'}
	<LoadFailed
		title="Loading the reach settings failed"
		error={form.loaded.current.error}
		onretry={() => form.loaded.reload()}
	/>
{:else if !form.edited}
	<ListSkeleton what="the reach settings" />
{:else}
	{@const view = form.edited.reach}
	{@const exposing = form.edited.public}
	{@const ports = view.ports}
	{@const only = ports.value.allow === 'only'}
	{@const listed = allowedPorts(ports.value.text)}
	{@const invalid = only && ports.value.text.trim() !== '' && listed === null}
	<SaveForm {form} what="the reach settings" ready={ports.locked || !only || listed !== null}>
		<Card.Root>
			<Card.Header>
				<Card.Title><h2>Reach</h2></Card.Title>
				<Card.Description>
					Whether members may give a sandbox an address on the home network, and on which ports.
					Corral gives the address; members choose the ports.
				</Card.Description>
			</Card.Header>
			<Card.Content class="grid gap-6">
				<Field.Field orientation="horizontal">
					<Switch
						id="reach-enabled"
						disabled={view.enabled.locked}
						aria-describedby={view.enabled.locked
							? 'reach-enabled-locked reach-enabled-hint'
							: 'reach-enabled-hint'}
						bind:checked={view.enabled.value}
					/>
					<Field.Content>
						<div class="flex flex-wrap items-center gap-2">
							<Field.Label for="reach-enabled">Members may ask for an address</Field.Label>
							{#if view.enabled.locked}
								<ConfigBadge state="locked" id="reach-enabled-locked" />
							{/if}
						</div>
						<Field.Description id="reach-enabled-hint">
							Turning it off refuses new requests. A sandbox that has an address keeps it until its
							next start.
						</Field.Description>
					</Field.Content>
				</Field.Field>

				<Field.Field class="sm:max-w-sm">
					<div class="flex flex-wrap items-center gap-2">
						<Field.Label for="reach-max-per-member">Sandboxes with reach per member</Field.Label>
						{#if view.maxPerMember.locked}
							<ConfigBadge state="locked" id="reach-max-per-member-locked" />
						{/if}
					</div>
					<Input
						id="reach-max-per-member"
						type="number"
						inputmode="numeric"
						min={1}
						step={1}
						required
						disabled={view.maxPerMember.locked}
						aria-describedby={view.maxPerMember.locked
							? 'reach-max-per-member-locked reach-max-per-member-hint'
							: 'reach-max-per-member-hint'}
						bind:value={view.maxPerMember.value}
					/>
					<Field.Description id="reach-max-per-member-hint">
						How many of each member's sandboxes may have an address at once. Lowering it leaves the
						addresses they have.
					</Field.Description>
				</Field.Field>

				<Field.Set
					aria-labelledby="reach-ports-legend"
					aria-describedby={ports.locked ? 'reach-ports-locked' : undefined}
				>
					<Field.Legend variant="label" class="flex flex-wrap items-center gap-2">
						<span id="reach-ports-legend">Ports</span>
						{#if ports.locked}
							<ConfigBadge state="locked" id="reach-ports-locked" />
						{/if}
					</Field.Legend>
					<RadioGroup.Root bind:value={ports.value.allow} disabled={ports.locked} class="gap-3">
						{#each choices as choice (choice.allow)}
							<Field.Field orientation="horizontal">
								<RadioGroup.Item
									value={choice.allow}
									id="reach-ports-{choice.allow}"
									aria-describedby="reach-ports-{choice.allow}-hint"
								/>
								<Field.Content>
									<Field.Label for="reach-ports-{choice.allow}">{choice.label}</Field.Label>
									<Field.Description id="reach-ports-{choice.allow}-hint">
										{choice.hint}
									</Field.Description>
								</Field.Content>
							</Field.Field>
						{/each}
					</RadioGroup.Root>
					{#if only}
						<Field.Field class="sm:max-w-md" data-invalid={invalid ? true : undefined}>
							<Field.Label for="reach-ports-allowed">Allowed ports</Field.Label>
							<Input
								id="reach-ports-allowed"
								class="font-mono"
								placeholder="8080/tcp 53/udp"
								autocomplete="off"
								autocapitalize="none"
								spellcheck={false}
								disabled={ports.locked}
								aria-invalid={invalid ? true : undefined}
								aria-describedby="reach-ports-rule"
								bind:value={ports.value.text}
							/>
							{#if invalid}
								<Field.Error id="reach-ports-rule">{ALLOWED_PORTS_RULE}</Field.Error>
							{:else}
								<Field.Description id="reach-ports-rule">{ALLOWED_PORTS_RULE}</Field.Description>
							{/if}
						</Field.Field>
					{/if}
				</Field.Set>
			</Card.Content>
		</Card.Root>

		<Card.Root>
			<Card.Header>
				<Card.Title><h2>Public</h2></Card.Title>
				<Card.Description>
					Whether members may expose their sandboxes' ports through the tunnel: at public hostnames,
					or at private addresses for members running WARP.
				</Card.Description>
			</Card.Header>
			<Card.Content class="grid gap-6">
				<Field.Field orientation="horizontal">
					<Switch
						id="public-enabled"
						disabled={exposing.enabled.locked || !exposing.tunnelAvailable}
						aria-describedby={exposing.enabled.locked
							? 'public-enabled-locked public-enabled-hint'
							: 'public-enabled-hint'}
						bind:checked={exposing.enabled.value}
					/>
					<Field.Content>
						<div class="flex flex-wrap items-center gap-2">
							<Field.Label for="public-enabled">Members may expose ports</Field.Label>
							{#if exposing.enabled.locked}
								<ConfigBadge state="locked" id="public-enabled-locked" />
							{/if}
						</div>
						<Field.Description id="public-enabled-hint">
							{#if exposing.tunnelAvailable}
								Turning it off refuses new exposures; the ports exposed now stay.
							{:else}
								Set a tunnel in the config file first.
							{/if}
						</Field.Description>
					</Field.Content>
				</Field.Field>

				<Field.Field class="sm:max-w-sm">
					<div class="flex flex-wrap items-center gap-2">
						<Field.Label for="public-max-per-member">Exposed ports per member</Field.Label>
						{#if exposing.maxPerMember.locked}
							<ConfigBadge state="locked" id="public-max-per-member-locked" />
						{/if}
					</div>
					<Input
						id="public-max-per-member"
						type="number"
						inputmode="numeric"
						min={1}
						step={1}
						required
						disabled={exposing.maxPerMember.locked}
						aria-describedby={exposing.maxPerMember.locked
							? 'public-max-per-member-locked public-max-per-member-hint'
							: 'public-max-per-member-hint'}
						bind:value={exposing.maxPerMember.value}
					/>
					<Field.Description id="public-max-per-member-hint">
						How many ports each member may expose at once, across their sandboxes. Lowering it
						leaves the ports they expose.
					</Field.Description>
				</Field.Field>

				<HostnameTemplates
					id="public-templates"
					locked={exposing.templates.locked}
					bind:templates={exposing.templates.value}
				/>

				<Field.Field class="sm:max-w-sm">
					<div class="flex flex-wrap items-center gap-2">
						<Field.Label for="public-private-pool">Private address pool</Field.Label>
						{#if exposing.privatePool.locked}
							<ConfigBadge state="locked" id="public-private-pool-locked" />
						{/if}
					</div>
					<Input
						id="public-private-pool"
						class="font-mono"
						autocomplete="off"
						autocapitalize="none"
						spellcheck={false}
						pattern={POOL_PATTERN}
						disabled={exposing.privatePool.locked}
						aria-describedby={exposing.privatePool.locked
							? 'public-private-pool-locked public-private-pool-hint'
							: 'public-private-pool-hint'}
						bind:value={exposing.privatePool.value}
					/>
					<Field.Description id="public-private-pool-hint">{POOL_HELP}</Field.Description>
				</Field.Field>
			</Card.Content>
		</Card.Root>
	</SaveForm>
{/if}
