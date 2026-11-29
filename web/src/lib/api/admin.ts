import { api } from './client.js';
import type {
	AllowanceChange,
	HostnamePreview,
	HostnamePreviewRequest,
	HostnamePreviews,
	HostnameTemplatesChange,
	OwnedSandbox,
	SandboxDetails,
	User
} from './generated/index.js';

export function users(): Promise<User[]> {
	return api.get<User[]>('/api/admin/users');
}

export function setEnabled(user: User, enabled: boolean): Promise<User> {
	return api.post<User>(`/api/admin/users/${user.id}/${enabled ? 'enable' : 'disable'}`);
}

/** How many sandboxes the user may have in place of the limit, or with `null` the limit again. */
export function setAllowance(user: User, maxSandboxes: number | null): Promise<User> {
	return api.put<User>(`/api/admin/users/${user.id}/allowance`, {
		maxSandboxes
	} satisfies AllowanceChange);
}

/** What names the user's next public hostnames, or with `null` the settings' templates again. */
export function setHostnameTemplates(user: User, templates: string[] | null): Promise<User> {
	return api.put<User>(`/api/admin/users/${user.id}/hostname-templates`, {
		templates
	} satisfies HostnameTemplatesChange);
}

/**
 * The hostname each template gives `user` on its own, or the sentence refusing it, with `null`
 * for the admin asking.
 */
export async function previewTemplates(
	templates: string[],
	user: string | null
): Promise<HostnamePreview[]> {
	const answer = await api.post<HostnamePreviews>('/api/admin/public/preview', {
		templates,
		user
	} satisfies HostnamePreviewRequest);
	return answer.previews;
}

/** Deletes the user with their sandboxes, keys and setup, or finishes a failed deletion. */
export function deleteUser(user: User): Promise<void> {
	return api.delete(`/api/admin/users/${user.id}`);
}

export function allSandboxes(): Promise<OwnedSandbox[]> {
	return api.get<OwnedSandbox[]>('/api/admin/sandboxes');
}

const sandbox = (handle: string, name: string) => `/api/admin/sandboxes/${handle}/${name}`;

/** The sandbox with what its engine reports about how it runs. */
export function sandboxDetails(handle: string, name: string): Promise<SandboxDetails> {
	return api.get<SandboxDetails>(sandbox(handle, name));
}

/** Wakes the sandbox of `handle`, answering it as it is once started. */
export function wakeSandbox(handle: string, name: string): Promise<OwnedSandbox> {
	return api.post<OwnedSandbox>(`${sandbox(handle, name)}/wake`);
}

export function sleepSandbox(handle: string, name: string): Promise<void> {
	return api.post(`${sandbox(handle, name)}/sleep`);
}

export function restartSandbox(handle: string, name: string): Promise<void> {
	return api.post(`${sandbox(handle, name)}/restart`);
}

/** Deletes the sandbox of `handle` with its home directory. */
export function deleteSandbox(handle: string, name: string): Promise<void> {
	return api.delete(sandbox(handle, name));
}
