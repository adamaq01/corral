<script lang="ts">
	import { untrack } from 'svelte';
	import * as admin from '#lib/api/admin.js';
	import type { User } from '#lib/api/generated/index.js';
	import FormDialog from '#lib/components/form-dialog.svelte';
	import HostnameTemplates from '#lib/components/hostname-templates.svelte';
	import * as Field from '#lib/components/ui/field/index.js';
	import * as RadioGroup from '#lib/components/ui/radio-group/index.js';
	import { templatesChange } from '#lib/settings.js';

	let {
		open = $bindable(),
		user,
		defaults,
		previewed,
		onsaved
	}: {
		open: boolean;
		user: User;
		/** The templates of the settings, which name the hostnames of everyone without their own. */
		defaults: string[];
		/** Each template shows the hostname it gives them, which a tunnel's domain needs. */
		previewed: boolean;
		onsaved: (user: User) => void;
	} = $props();

	let choice = $state<'defaults' | 'own'>('defaults');
	let templates = $state<string[]>([]);

	$effect(() => {
		if (open) {
			untrack(() => {
				choice = user.hostnameTemplates ? 'own' : 'defaults';
				templates = [...(user.hostnameTemplates ?? defaults)];
			});
		}
	});

	function chose(value: string) {
		if (value === 'defaults') {
			templates = [...defaults];
		}
	}

	async function save() {
		onsaved(
			await admin.setHostnameTemplates(user, choice === 'own' ? templatesChange(templates) : null)
		);
	}
</script>

<FormDialog
	bind:open
	title="Hostname templates for {user.handle}"
	description="What names the public hostnames {user.handle} exposes from now on. The hostnames they have now stay."
	submit="Save templates"
	onsubmit={save}
>
	<Field.Set>
		<Field.Legend variant="label">Templates</Field.Legend>
		<RadioGroup.Root bind:value={choice} onValueChange={chose}>
			<Field.Field orientation="horizontal">
				<RadioGroup.Item
					value="defaults"
					id="templates-defaults"
					aria-describedby="templates-defaults-hint"
				/>
				<Field.Content>
					<Field.Label for="templates-defaults">Use the defaults</Field.Label>
					<Field.Description id="templates-defaults-hint">
						The templates in Settings > Reach, like everyone without their own.
					</Field.Description>
				</Field.Content>
			</Field.Field>
			<Field.Field orientation="horizontal">
				<RadioGroup.Item value="own" id="templates-own" aria-describedby="templates-own-hint" />
				<Field.Content>
					<Field.Label for="templates-own">Use their own</Field.Label>
					<Field.Description id="templates-own-hint">
						The list below, in place of the defaults.
					</Field.Description>
				</Field.Content>
			</Field.Field>
		</RadioGroup.Root>
	</Field.Set>
	<HostnameTemplates
		id="member-templates"
		user={previewed ? user.handle : undefined}
		bind:templates
		onedit={() => (choice = 'own')}
	/>
</FormDialog>
