<script lang="ts">
	import type { OfferedPorts } from '#lib/api/generated/index.js';
	import { Checkbox } from '#lib/components/ui/checkbox/index.js';
	import * as Field from '#lib/components/ui/field/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import { PORTS_RULE, parsePorts, portLabel } from '#lib/sandbox.js';

	let {
		offered,
		text = $bindable(),
		checked = $bindable(),
		disabled = false
	}: {
		offered: OfferedPorts;
		/** The ports typed, where any port goes. */
		text: string;
		/** The labels of the ports checked off, where the admin allows a list. */
		checked: string[];
		disabled?: boolean;
	} = $props();

	const invalid = $derived(text.trim() !== '' && parsePorts(text) === null);
</script>

{#if offered === 'any'}
	<Field.Field data-invalid={invalid ? true : undefined}>
		<Field.Label for="sandbox-ports">Ports</Field.Label>
		<Input
			id="sandbox-ports"
			aria-describedby="sandbox-ports-rule"
			aria-invalid={invalid ? true : undefined}
			bind:value={text}
			placeholder="8080/tcp 9000/udp"
			autocomplete="off"
			autocapitalize="none"
			spellcheck={false}
			{disabled}
		/>
		{#if invalid}
			<Field.Error id="sandbox-ports-rule">{PORTS_RULE}</Field.Error>
		{:else}
			<Field.Description id="sandbox-ports-rule">{PORTS_RULE}</Field.Description>
		{/if}
	</Field.Field>
{:else}
	<Field.Description id="sandbox-ports-hint">The ports the admin allows.</Field.Description>
	<ul class="grid gap-1" aria-label="Ports" aria-describedby="sandbox-ports-hint">
		{#each offered as port (portLabel(port))}
			{@const label = portLabel(port)}
			<li>
				<label
					class="flex cursor-pointer items-center gap-3 rounded-md border px-3 py-2.5 has-disabled:cursor-not-allowed has-data-checked:border-primary/50 has-data-checked:bg-primary/5"
				>
					<Checkbox
						bind:checked={
							() => checked.includes(label),
							(on) => (checked = on ? [...checked, label] : checked.filter((was) => was !== label))
						}
						{disabled}
					/>
					<span class="font-mono text-sm">{label}</span>
				</label>
			</li>
		{/each}
	</ul>
{/if}
