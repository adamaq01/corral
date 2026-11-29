import { api } from './client.js';
import type {
	Catalog,
	CreateSandbox,
	ExposeChange,
	Port,
	ReachRequest,
	Sandbox,
	Wake
} from './generated/index.js';

const path = (name: string) => `/api/sandboxes/${encodeURIComponent(name)}`;

export const sandboxes = {
	list: () => api.get<Sandbox[]>('/api/sandboxes'),
	get: (name: string) => api.get<Sandbox>(path(name)),
	create: (request: CreateSandbox) => api.post<Sandbox>('/api/sandboxes', request),
	wake: (name: string) => api.post<Wake>(`${path(name)}/wake`),
	sleep: (name: string) => api.post(`${path(name)}/sleep`),
	restart: (name: string) => api.post(`${path(name)}/restart`),
	makeDefault: (name: string) => api.post(`${path(name)}/default`),
	/** Cancels a deletion `corral delete` scheduled; the sandbox stays asleep. */
	cancelDeletion: (name: string) => api.delete(`${path(name)}/deletion`),
	/** Applied at the sandbox's next start. */
	setReach: (name: string, request: ReachRequest) =>
		api.put<Sandbox>(`${path(name)}/reach`, request),
	/** The reach goes at the sandbox's next start. */
	clearReach: (name: string) => api.delete<Sandbox>(`${path(name)}/reach`),
	expose: (name: string, change: ExposeChange) =>
		api.put<Sandbox>(`${path(name)}/exposures`, change),
	unexpose: (name: string, port: Port) =>
		api.delete<Sandbox>(`${path(name)}/exposures/${port.number}-${port.protocol}`),
	remove: (name: string) => api.delete(path(name)),
	catalog: () => api.get<Catalog>('/api/catalog')
};
