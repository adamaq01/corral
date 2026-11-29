<script lang="ts">
	import ArrowDownIcon from '@lucide/svelte/icons/arrow-down';
	import ArrowUpIcon from '@lucide/svelte/icons/arrow-up';
	import PlusIcon from '@lucide/svelte/icons/plus';
	import XIcon from '@lucide/svelte/icons/x';
	import { tick } from 'svelte';
	import * as admin from '#lib/api/admin.js';
	import type { HostnamePreview } from '#lib/api/generated/index.js';
	import ConfigBadge from '#lib/components/settings/config-badge.svelte';
	import { Button } from '#lib/components/ui/button/index.js';
	import * as Field from '#lib/components/ui/field/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import { MAX_TEMPLATES, TEMPLATES_HELP, templatesChange } from '#lib/settings.js';

	/**
	 * An ordered list of hostname templates, one per line, to add to, remove from and reorder, each
	 * with the hostname it gives `user`.
	 */
	let {
		templates = $bindable(),
		id,
		locked = false,
		user,
		onedit
	}: {
		/** Tried first to last. */
		templates: string[];
		/** Prefixes the ids of its fields. */
		id: string;
		/** The config file sets them. */
		locked?: boolean;
		/** The handle whose hostnames the templates preview; without one, none shows. */
		user?: string;
		/** After each change made here. */
		onedit?: () => void;
	} = $props();

	const PREVIEW_DELAY_MS = 300;

	const part = (index: number, name: 'text' | 'up' | 'down' | 'preview') =>
		`${id}-${index}-${name}`;
	const opposite = { up: 'down', down: 'up' } as const;
	const full = $derived(templates.length >= MAX_TEMPLATES);

	const sent = $derived(templatesChange(templates));
	let previews = $state<HostnamePreview[]>([]);
	let previewed = false;

	$effect(() => {
		const asked = sent;
		const handle = user;
		if (!handle || asked.length === 0) {
			return;
		}
		let current = true;
		const timer = setTimeout(
			async () => {
				const answer = await admin.previewTemplates(asked, handle).catch(() => null);
				if (current && answer) {
					previews = answer;
				}
			},
			previewed ? PREVIEW_DELAY_MS : 0
		);
		previewed = true;
		return () => {
			current = false;
			clearTimeout(timer);
		};
	});

	/** The preview of the line at `index`, while it is of the template there now. */
	function previewAt(index: number): HostnamePreview | undefined {
		const preview = previews[index];
		return preview?.template === sent[index] ? preview : undefined;
	}

	async function edited(focus: string) {
		onedit?.();
		await tick();
		document.getElementById(focus)?.focus();
	}

	function add() {
		templates = [...templates, ''];
		void edited(part(templates.length - 1, 'text'));
	}

	function move(from: number, to: number) {
		templates = templates.with(from, templates[to]).with(to, templates[from]);
		const way = to < from ? 'up' : 'down';
		const atEdge = to === 0 || to === templates.length - 1;
		void edited(part(to, atEdge ? opposite[way] : way));
	}

	function remove(index: number) {
		templates = templates.toSpliced(index, 1);
		void edited(part(Math.min(index, templates.length - 1), 'text'));
	}
</script>

<Field.Set
	aria-labelledby="{id}-legend"
	aria-describedby={locked ? `${id}-locked ${id}-help` : `${id}-help`}
>
	<Field.Legend variant="label" class="flex flex-wrap items-center gap-2">
		<span id="{id}-legend">Hostname templates</span>
		{#if locked}
			<ConfigBadge state="locked" id="{id}-locked" />
		{/if}
	</Field.Legend>
	<Field.Description id="{id}-help">{TEMPLATES_HELP}</Field.Description>
	<ol class="grid gap-2" aria-labelledby="{id}-legend">
		{#each templates, index}
			{@const number = index + 1}
			{@const preview = previewAt(index)}
			<li class="grid gap-1">
				<div class="flex items-center gap-1">
					<Input
						id={part(index, 'text')}
						class="min-w-0 flex-1 font-mono"
						aria-label="Template {number}"
						aria-describedby={preview ? part(index, 'preview') : undefined}
						autocomplete="off"
						autocapitalize="none"
						spellcheck={false}
						required
						disabled={locked}
						bind:value={templates[index]}
						oninput={() => onedit?.()}
					/>
					<Button
						id={part(index, 'up')}
						variant="ghost"
						size="icon"
						aria-label="Move template {number} up"
						disabled={locked || index === 0}
						onclick={() => move(index, index - 1)}
					>
						<ArrowUpIcon />
					</Button>
					<Button
						id={part(index, 'down')}
						variant="ghost"
						size="icon"
						aria-label="Move template {number} down"
						disabled={locked || index === templates.length - 1}
						onclick={() => move(index, index + 1)}
					>
						<ArrowDownIcon />
					</Button>
					<Button
						variant="ghost"
						size="icon"
						aria-label="Remove template {number}"
						disabled={locked || templates.length === 1}
						onclick={() => remove(index)}
					>
						<XIcon />
					</Button>
				</div>
				{#if preview?.hostname}
					<p
						id={part(index, 'preview')}
						class="px-2.5 font-mono text-sm break-all text-muted-foreground"
					>
						<span aria-hidden="true">→</span>
						{preview.hostname}
					</p>
				{:else if preview?.refusal}
					<p id={part(index, 'preview')} class="px-2.5 text-sm text-destructive">
						{preview.refusal}
					</p>
				{/if}
			</li>
		{/each}
	</ol>
	<div class="flex flex-wrap items-center gap-3">
		<Button
			variant="outline"
			size="sm"
			disabled={locked || full}
			aria-describedby={full ? `${id}-full` : undefined}
			onclick={add}
		>
			<PlusIcon />
			Add template
		</Button>
		{#if full && !locked}
			<span id="{id}-full" class="text-sm text-muted-foreground">
				A list holds at most {MAX_TEMPLATES} templates.
			</span>
		{/if}
	</div>
</Field.Set>
