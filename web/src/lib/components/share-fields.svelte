<script lang="ts">
	import * as Field from '#lib/components/ui/field/index.js';
	import { Textarea } from '#lib/components/ui/textarea/index.js';
	import { SHARE_SOURCES, sharedEntries, type ShareText } from '#lib/sandbox.js';

	let {
		text = $bindable(),
		email
	}: {
		text: ShareText;
		/** The member's email address, which a shared hostname always lets in. */
		email: string | null;
	} = $props();
</script>

<Field.Description>
	{email ? `You can always open it, as ${email}.` : ''}
	Share it with at least one address, group or member.
</Field.Description>
{#each SHARE_SOURCES as source (source.key)}
	{@const invalid = sharedEntries(text[source.key], source.pattern) === null}
	<Field.Field data-invalid={invalid ? true : undefined}>
		<Field.Label for="share-{source.key}">{source.label}</Field.Label>
		<Textarea
			id="share-{source.key}"
			aria-describedby="share-{source.key}-rule"
			aria-invalid={invalid ? true : undefined}
			bind:value={text[source.key]}
			placeholder={source.placeholder}
			autocomplete="off"
			autocapitalize="none"
			spellcheck={false}
		/>
		{#if invalid}
			<Field.Error id="share-{source.key}-rule">{source.rule}</Field.Error>
		{:else}
			<Field.Description id="share-{source.key}-rule">{source.rule}</Field.Description>
		{/if}
	</Field.Field>
{/each}
