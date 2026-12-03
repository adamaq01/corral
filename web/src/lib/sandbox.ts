import type {
	Audience,
	ExposedPort,
	ExposureKind,
	OfferedPorts,
	Port,
	Protocol,
	Reach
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
