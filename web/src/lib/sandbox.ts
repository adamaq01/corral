import type {
	Audience,
	ExposedPort,
	ExposureKind,
	OfferedPorts,
	Port,
	Protocol,
	Reach,
	Share
} from '#lib/api/generated/index.js';

/** The repository URLs the server takes: no login in an https:// one, no password in any. */
export const REPOSITORY_PATTERN =
	/^(?=[^\p{White_Space}\p{Cc}]{1,1024}$)(?:(?:https:\/\/|ssh:\/\/(?:(?!-)[^\/:]*@)?)(?!-)[^\/@]+(?:\/.*)?|file:\/\/\/.+|(?!.*:\/\/)(?!-)[^\/:@]+@(?!-)[^\/:@]+:.+)$/u;

export const REPOSITORY_RULE =
	'An https://, ssh:// or git@host:path address, with no password in it.';

/** The branch names the server takes. */
export const BRANCH_PATTERN = /^(?!-)(?!.*\.\.)[^\p{White_Space}\p{Cc}~^:?*\[\\]{1,255}$/u;

export const BRANCH_RULE =
	'A git branch name, with no spaces, .., ~, ^, :, ?, *, [ or \\ in it, and no - first.';

/** The directory in the home the server clones `url` into. */
export function cloneDirectory(url: string): string {
	const scheme = url.indexOf('://');
	const rest = scheme === -1 ? url : url.slice(scheme + 3);
	const split = rest.indexOf(scheme === -1 ? ':' : '/');
	const path = split === -1 ? '' : rest.slice(split + 1);
	const last = path.replace(/\/+$/, '').split('/').pop() ?? '';
	const name = last.endsWith('.git') ? last.slice(0, -4) : last;
	return ['', '.', '..'].includes(name) ? 'repo' : name;
}

/** A port as the server writes it, such as `8080/tcp`. */
export const PORT_PATTERN = /^([1-9][0-9]{0,4})\/(tcp|udp)$/;

export const PORTS_RULE = 'Up to 16 ports, each as number/tcp or number/udp, not 22.';

const MAX_PORT = 65535;
const SSH_PORT = 22;
const MAX_PORTS = 16;

export function portLabel(port: Port): string {
	return `${port.number}/${port.protocol}`;
}

/**
 * The ports `text` lists between spaces or commas, each once; null when one breaks the rule or
 * there are more than `max`.
 */
export function parsePorts(text: string, max = MAX_PORTS): Port[] | null {
	const ports: Port[] = [];
	for (const written of text.split(/[\s,]+/).filter(Boolean)) {
		const match = PORT_PATTERN.exec(written);
		const number = Number(match?.[1]);
		if (!match || number > MAX_PORT || number === SSH_PORT) {
			return null;
		}
		const protocol = match[2] as Protocol;
		if (!ports.some((port) => port.number === number && port.protocol === protocol)) {
			ports.push({ number, protocol });
		}
	}
	return ports.length > max ? null : ports;
}

export function shownPorts(reach: Reach): Port[] {
	return reach.ports.length > 0 ? reach.ports : (reach.requested ?? []);
}

/**
 * The ports a member chose: those `text` lists when any port goes, else those of the admin's
 * list whose labels are `checked`. Null when the text breaks the rule.
 */
export function chosenPorts(offered: OfferedPorts, text: string, checked: string[]): Port[] | null {
	return offered === 'any'
		? parsePorts(text)
		: offered.filter((port) => checked.includes(portLabel(port)));
}

export const EXPOSED_PORT_RULES: Record<ExposureKind, string> = {
	hostname: 'A port as number/tcp, not 22.',
	private: 'A port as number/tcp or number/udp, not 22.'
};

export const AUDIENCES: Record<Audience, string> = {
	'only-me': 'Only me',
	people: 'People',
	anyone: 'Anyone'
};

/** Whom a hostname is open to, as the confirmation of a change says. */
export const OPEN_TO: Record<Audience, string> = {
	'only-me': 'you',
	people: 'the people you named',
	anyone: 'anyone'
};

/**
 * Who may open a hostname, as its row says: People with how many it is shared with, and whether a
 * change of that is still being applied.
 */
export function audienceLabel(
	audience: Audience,
	{ share, audiencePending }: Pick<ExposedPort, 'share' | 'audiencePending'>
): string {
	const who =
		audience === 'people' && share ? `People (${sharedWith(share)})` : AUDIENCES[audience];
	return audiencePending ? `${who} (being updated)` : who;
}

function sharedWith(share: Share): number {
	return share.emails.length + share.groups.length + share.members.length;
}

const MAX_SHARED = 32;

/** What a hostname is shared with as typed: each source's entries, one per line. */
export type ShareText = Record<keyof Share, string>;

/** The sources a hostname is shared from, each with the rule its entries keep. */
export const SHARE_SOURCES: {
	key: keyof Share;
	label: string;
	placeholder: string;
	rule: string;
	pattern: RegExp;
}[] = [
	{
		key: 'emails',
		label: 'Email addresses',
		placeholder: 'ada@example.com',
		rule: 'Up to 32, one per line, each a name, one @ and a domain, without spaces.',
		pattern: /^(?=[^\p{White_Space}\p{Cc}]{1,254}$)[^@]+@[^@]+$/u
	},
	{
		key: 'groups',
		label: 'Groups',
		placeholder: 'family',
		rule: 'Up to 32, one per line, each a group where people sign in, up to 128 characters.',
		pattern: /^\P{Cc}{1,128}$/u
	},
	{
		key: 'members',
		label: 'Members',
		placeholder: 'ada',
		rule: "Up to 32, one per line, each a Corral member's name: a to z, 0 to 9 and -.",
		pattern: /^[a-z0-9-]{1,32}$/
	}
];

/**
 * The entries `text` lists one per line, each once; null when one breaks `pattern` or there are
 * more than 32.
 */
export function sharedEntries(text: string, pattern: RegExp): string[] | null {
	const entries = [...new Set(text.split('\n').map((line) => line.trim()))].filter(Boolean);
	return entries.length <= MAX_SHARED && entries.every((entry) => pattern.test(entry))
		? entries
		: null;
}

/** The share `text` names; null when a source breaks its rule or it names nobody. */
export function sharedFrom(text: ShareText): Share | null {
	const share: Share = { emails: [], groups: [], members: [] };
	for (const { key, pattern } of SHARE_SOURCES) {
		const entries = sharedEntries(text[key], pattern);
		if (!entries) {
			return null;
		}
		share[key] = entries;
	}
	return sharedWith(share) > 0 ? share : null;
}

export function shareText(share: Share | null): ShareText {
	return {
		emails: share?.emails.join('\n') ?? '',
		groups: share?.groups.join('\n') ?? '',
		members: share?.members.join('\n') ?? ''
	};
}

/** The one port `text` names, when it keeps the rule for `kind`. */
export function exposedPort(text: string, kind: ExposureKind): Port | null {
	const port = parsePorts(text, 1)?.[0];
	return port && (kind === 'private' || port.protocol === 'tcp') ? port : null;
}

/** Where the exposed port answers, or null while its private address is still to come. */
export function exposedAt(exposed: ExposedPort, privateAddress: string | null): string | null {
	if (exposed.hostname) {
		return `https://${exposed.hostname}`;
	}
	return privateAddress ? `${privateAddress}:${exposed.port.number}` : null;
}
