<script lang="ts">
	import * as settings from '#lib/api/settings.js';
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
		allowedPorts,
		reachChange,
		reachView,
		type AllowedPortsForm
	} from '#lib/settings.js';

	const form = new SettingsForm(
		async () => reachView(await settings.reach()),
		(view) => settings.setReach(reachChange(view)),
		'Saved the reach settings'
	);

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
	{@const view = form.edited}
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
	</SaveForm>
{/if}
