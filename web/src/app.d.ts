declare global {
	namespace App {
		interface Error {
			/** Corral could not be reached, rather than answering with a failure. */
			unreachable?: boolean;
		}
	}
}

export {};
