// reads and drives the client's windows as a screen reader would

import { spawn } from 'node:child_process';
import { createInterface } from 'node:readline';
import { setTimeout as sleep } from 'node:timers/promises';

/** accessibility tree node exposed by Phoenix over AT-SPI */
export interface Node {
	role: string;
	name: string;
	/** Phoenix's accessible ID, e.g. `chat-composer`, if present */
	id: string;
	children: Node[];
}

/** node filter; `name` matches by prefix */
export type Want = Partial<Pick<Node, 'role' | 'name' | 'id'>>;

/** AT-SPI and libei automation client for Phoenix windows */
export interface Ui {
	/**
	 * captures the accessibility tree of every Phoenix window.
	 *
	 * @returns top-level window nodes
	 */
	tree(): Promise<Node[]>;
	/**
	 * formats the current accessibility tree as indented text.
	 *
	 * @returns indented tree dump
	 */
	print(): Promise<string>;
	/**
	 * waits until a node matching `want` appears.
	 *
	 * @param want node filter
	 * @param timeout maximum wait in milliseconds
	 * @returns first matching node
	 * @throws if no matching node appears before `timeout`
	 */
	see(want: Want, timeout?: number): Promise<Node>;
	/**
	 * checks whether a node matching `want` is currently present.
	 *
	 * @param want node filter
	 * @returns whether a match exists
	 */
	has(want: Want): Promise<boolean>;
	/**
	 * waits for a node matching `want` and triggers its default AT-SPI action.
	 *
	 * @param want node filter
	 * @param timeout maximum wait in milliseconds
	 * @throws if no matching node appears before `timeout`
	 */
	click(want: Want, timeout?: number): Promise<void>;
	/**
	 * waits for a node matching `want` and reads its AT-SPI text content.
	 *
	 * @param want node filter
	 * @param timeout maximum wait in milliseconds
	 * @returns node text
	 * @throws if no matching node appears before `timeout`
	 */
	text(want: Want, timeout?: number): Promise<string>;
	/**
	 * waits for a node matching `want` and moves keyboard focus to it (for off-screen controls that `click`
	 * doesn't reach; press `Return` to activate).
	 *
	 * @param want node filter
	 * @param timeout maximum wait in milliseconds
	 * @throws if no matching node appears before `timeout`
	 */
	focus(want: Want, timeout?: number): Promise<void>;
	/**
	 * types unshifted characters through libei into the focused widget (an open channel's composer accepts
	 * input without being clicked).
	 *
	 * @param text lowercase letters, digits, spaces, and unshifted punctuation
	 */
	type(text: string): Promise<void>;
	/**
	 * presses a key or key chord through libei, e.g. `press('Control', 'f')`.
	 *
	 * @param keys key names held down in order and released in reverse
	 */
	press(...keys: string[]): Promise<void>;
	/** terminates the helper process */
	close(): void;
}

const lines = (nodes: Node[], depth = 0): string[] =>
	nodes.flatMap(({ role, name, id, children }) => [
		`${'  '.repeat(depth)}${role}${name && ` ${JSON.stringify(name)}`}${id && ` #${id}`}`,
		...lines(children, depth + 1),
	]);

const search = (nodes: Node[], want: Want): Node | undefined => {
	for (const node of nodes) {
		const matches =
			(want.role === undefined || node.role === want.role) &&
			(want.id === undefined || node.id === want.id) &&
			node.name.startsWith(want.name ?? '');
		const found = matches ? node : search(node.children, want);
		if (found) {
			return found;
		}
	}
	return undefined;
};

/**
 * spawns the `ui.py` accessibility helper and returns a client for driving Phoenix's UI.
 *
 * @returns UI automation client
 */
export const openUi = (): Ui => {
	// use system Python for PyGObject / AT-SPI bindings
	const python = spawn('/usr/bin/python3', [new URL('ui.py', import.meta.url).pathname], {
		stdio: ['pipe', 'pipe', 'inherit'],
	});
	const replies = createInterface({ input: python.stdout })[Symbol.asyncIterator]();
	let last: Promise<unknown> = Promise.resolve();

	const ask = (request: object): Promise<any> => {
		const answer = last.then(async () => {
			python.stdin.write(`${JSON.stringify(request)}\n`);
			const { value, done } = await replies.next();
			if (done) {
				throw new Error('ui.py quit');
			}
			const { result, error } = JSON.parse(value);
			if (error) {
				throw new Error(error);
			}
			return result;
		});
		last = answer.catch(() => {});
		return answer;
	};
	const until = async <T>(want: Want, timeout: number, attempt: () => Promise<T | undefined>): Promise<T> => {
		const deadline = Date.now() + timeout;
		while (true) {
			const result = await attempt();
			if (result) {
				return result;
			}
			if (Date.now() > deadline) {
				throw new Error(`no ${JSON.stringify(want)} in the UI, which shows:\n${await ui.print()}`);
			}
			await sleep(100);
		}
	};

	const ui: Ui = {
		tree: () => ask({ action: 'tree' }),
		print: async () => lines(await ui.tree()).join('\n'),
		see: (want, timeout = 10_000) => until(want, timeout, async () => search(await ui.tree(), want)),
		has: async (want) => search(await ui.tree(), want) !== undefined,
		async click(want, timeout = 10_000) {
			await until(want, timeout, () => ask({ action: 'click', want }));
		},
		async focus(want, timeout = 10_000) {
			await until(want, timeout, () => ask({ action: 'focus', want }));
		},
		text: (want, timeout = 10_000) =>
			until(want, timeout, async () => {
				const text = await ask({ action: 'text', want });
				return text === null ? undefined : { text };
			}).then(({ text }) => text),
		async type(text) {
			await ask({ action: 'press', keys: [...text].map((key) => [key]) });
		},
		async press(...keys) {
			await ask({ action: 'press', keys: [keys] });
		},
		close: () => python.stdin.end(),
	};
	return ui;
};
