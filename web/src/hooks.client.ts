import type { HandleClientError } from '@sveltejs/kit/hooks';
import { ApiError, UNREACHABLE, failureMessage } from '#lib/api/client.js';

/** A page's code the network lost, which Vite reports before SvelteKit hands the error on. */
const lostCode = new WeakSet<Error>();
addEventListener('vite:preloadError', (event) => lostCode.add(event.payload));

export const handleError: HandleClientError = ({ kind, error }) => {
	if (kind !== 'unknown') {
		return undefined;
	}
	const unreachable =
		error instanceof ApiError ? error.status === 0 : error instanceof Error && lostCode.has(error);
	return { message: unreachable ? UNREACHABLE : failureMessage(error), unreachable };
};
