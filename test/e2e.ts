// checks `acorn mcp` against a real client, signed into two accounts: each tool, as each account, and what Discord got

import assert from 'node:assert/strict';
import { execFileSync, spawn, spawnSync } from 'node:child_process';
import * as fs from 'node:fs';
import * as net from 'node:net';
import * as readline from 'node:readline';
import { setTimeout as sleep } from 'node:timers/promises';

import { connectMock } from '../mock/src/client.ts';
import type { HttpEntry } from '../mock/src/traffic.ts';
import * as seed from '../mock/src/world/seed.ts';

import { openUi } from './ui.ts';

const {
	DATA,
	XDG_RUNTIME_DIR,
	CLIENT_LOG,
	ACORN_BIN = '/acorn/target/release/acorn',
	MOCK_URL,
} = process.env as Record<string, string>;
const discord = connectMock(MOCK_URL);

// last observed output, included in timeout failure messages
let last: string | undefined;

const until = async (what: string, check: () => Promise<boolean> | boolean, timeout = 30_000) => {
	last = undefined;
	const deadline = Date.now() + timeout;
	while (true) {
		try {
			if (await check()) {
				return;
			}
		} catch {}
		assert.ok(
			Date.now() < deadline,
			`timed out waiting for ${what}${last === undefined ? '' : `, last saw: ${last}`}`,
		);
		await sleep(50);
	}
};

await until(
	'both accounts to connect',
	async () => (await discord.isConnected('me')) && (await discord.isConnected('alt')),
);
// without access to Phoenix the client stops at a screen that says so, and most of its UI never runs
if (process.platform === 'linux') {
	const ui = openUi();
	await ui.see({ role: 'landmark', name: 'Servers sidebar' }, 30_000);
	ui.close();
} else if (CLIENT_LOG) {
	await until('the home screen to load', () => fs.readFileSync(CLIENT_LOG, 'utf8').includes('screen=home'));
}

// #region MCP client

const ALL_TOOLS = [
	'get_guild',
	'get_media',
	'get_messages',
	'get_user',
	'list_channels',
	'list_guilds',
	'list_instances',
	'list_threads',
	'search_messages',
	'select_instance',
];

interface Result {
	text: string;
	isError: boolean;
	content: { type: string; text?: string; data?: string; mimeType?: string }[];
}

const startServer = (args: string[] = []) => {
	const child = spawn(ACORN_BIN, ['mcp', ...args], { stdio: ['pipe', 'pipe', 'inherit'] });
	const waiting = new Map<number, (message: any) => void>();
	const notifications: string[] = [];
	readline.createInterface({ input: child.stdout }).on('line', (line) => {
		const message = JSON.parse(line);
		if (message.id === undefined) {
			notifications.push(message.method);
			return;
		}
		waiting.get(message.id)?.(message);
		waiting.delete(message.id);
	});
	let nextId = 1;

	const ask = (method: string, params: object = {}): Promise<any> => {
		const id = nextId++;
		child.stdin.write(`${JSON.stringify({ jsonrpc: '2.0', id, method, params })}\n`);
		return new Promise((resolve) => waiting.set(id, resolve));
	};

	return {
		notifications,
		ask,
		async initialize() {
			const { result } = await ask('initialize', {
				protocolVersion: '2025-06-18',
				capabilities: {},
				clientInfo: { name: 'e2e' },
			});
			child.stdin.write(`${JSON.stringify({ jsonrpc: '2.0', method: 'notifications/initialized' })}\n`);
			return result;
		},
		async toolNames(): Promise<string[]> {
			const { result } = await ask('tools/list');
			return result.tools.map((tool: any) => tool.name).toSorted();
		},
		async call(name: string, toolArgs: object = {}): Promise<Result> {
			const { result, error } = await ask('tools/call', { name, arguments: toolArgs });
			assert.equal(error, undefined, `${name} failed: ${error?.message}`);
			const text = result.content
				.filter((block: any) => block.type === 'text')
				.map((block: any) => block.text)
				.join('\n');
			return { text, isError: result.isError === true, content: result.content };
		},
		async end() {
			child.stdin.end();
			await new Promise((resolve) => child.once('exit', resolve));
		},
	};
};

// before Discord is found, only the instance tools are there, and the rest come once it is
{
	const dir = fs.mkdtempSync(`${XDG_RUNTIME_DIR}/empty-`);
	const emptyStatus = spawnSync(ACORN_BIN, ['status', '--dir', dir], {
		encoding: 'utf8',
	});
	assert.equal(emptyStatus.status, 1);
	assert.match(emptyStatus.stdout, /no running Discord instance with acorn loaded/);

	const lonely = startServer(['--dir', dir]);
	const init = await lonely.initialize();
	assert.equal(init.capabilities.tools.listChanged, true);
	assert.match(init.instructions, /^No Discord instance is running yet/);
	assert.deepEqual(await lonely.toolNames(), ['list_instances', 'select_instance']);

	for (const file of fs.readdirSync(`${XDG_RUNTIME_DIR}/acorn`).filter((name) => name.endsWith('.json'))) {
		fs.copyFileSync(`${XDG_RUNTIME_DIR}/acorn/${file}`, `${dir}/${file}`);
	}
	await until('the Discord tools to be announced', () =>
		lonely.notifications.includes('notifications/tools/list_changed'),
	);
	assert.deepEqual(await lonely.toolNames(), ALL_TOOLS);
	await lonely.end();
}

const server = startServer();
const call = (name: string, args: object = {}) => server.call(name, args);

// calls a tool and asserts it didn't return an MCP error
const read = async (name: string, args: object = {}) => {
	const result = await call(name, args);
	assert.ok(!result.isError, `${name} ${JSON.stringify(args)} failed: ${result.text}`);
	return result.text;
};

const init = await server.initialize();
assert.equal(init.serverInfo.name, 'acorn');
assert.equal(init.instructions, undefined, 'Discord is running, so there should be nothing to explain');
assert.deepEqual(await server.toolNames(), ALL_TOOLS);

// #endregion

// #region instances

// the account in the background shows up once Phoenix is seen to have signed into it
let instances = '';
await until('both accounts in list_instances', async () => {
	instances = last = await read('list_instances');
	return instances.includes(seed.ME) && instances.includes(seed.ALT);
});
console.log(instances);
assert.match(instances, new RegExp(`^\\* [0-9a-f]{8}: .*@me.*${seed.ME}.*, in front$`, 'm'));
const altMatch = instances.match(new RegExp(`^  ([0-9a-f]{8}): .*@alt.*${seed.ALT}`, 'm'));
assert.ok(altMatch, 'alt instance should be listed');
const altId = altMatch[1];

{
	const statusOut = execFileSync(ACORN_BIN, ['status'], { encoding: 'utf8' });
	assert.match(statusOut, /ok\s+ready/);
	assert.match(statusOut, new RegExp(`@me.*${seed.ME}.*, in front`));
	assert.match(statusOut, new RegExp(`@alt.*${seed.ALT}`));
}

const missing = await call('select_instance', { id: '00000000' });
assert.ok(missing.isError);
assert.match(missing.text, /No running instance with id 00000000/);
assert.match(await read('list_instances'), /^\* .*@me/m, 'a failed selection should change nothing');

// switching accounts in Discord mustn't change whom the tools read as
{
	const prefs = `${DATA}/device_prefs.json`;
	const before = fs.readFileSync(prefs, 'utf8');
	fs.writeFileSync(prefs, JSON.stringify({ ...JSON.parse(before), 'desktop.main_account': seed.ALT }));
	assert.match(await read('list_instances'), new RegExp(`^\\* .*@me.*${seed.ME}`, 'm'));
	assert.match(await read('list_guilds'), new RegExp(seed.GUILD));
	fs.writeFileSync(prefs, before);
}

// #endregion

// #region the socket

{
	const socket = fs.readdirSync(`${XDG_RUNTIME_DIR}/acorn`).find((name) => name.endsWith('.sock'));
	const connection = net.connect(`${XDG_RUNTIME_DIR}/acorn/${socket}`);
	const replies = new Map<number, (reply: any) => void>();
	readline.createInterface({ input: connection }).on('line', (line) => {
		const reply = JSON.parse(line);
		replies.get(reply.id)?.(reply);
	});
	let id = 0;
	const send = (method: string, params: object = {}): Promise<any> => {
		connection.write(`${JSON.stringify({ id: ++id, method, params })}\n`);
		return new Promise((resolve) => replies.set(id, resolve));
	};

	assert.match((await send('write')).error, /no method named write/);
	assert.match(
		(await send('get', { account: seed.STRANGER, path: '/users/@me' })).error,
		/hasn't signed into/,
	);
	for (const path of ['/%2e%2e/x', '/%2E./x', '/\\..\\x', '/channels/../x', 'users/@me', '/a b']) {
		assert.ok((await send('get', { account: seed.ME, path })).error, `${path} should be refused`);
	}
	const { result } = await send('get', { account: seed.ME, path: '/users/@me' });
	assert.deepEqual(Object.keys(result), ['status', 'body']);
	assert.equal(result.status, 200);
	assert.equal(JSON.parse(result.body).id, seed.ME);
	assert.ok(!JSON.stringify(result).includes('authorization'));
	connection.end();
}

// #endregion

// #region reading as the account in front

const guilds = await read('list_guilds');
assert.match(guilds, new RegExp(`^Aviary \\(${seed.GUILD}\\)`, 'm'));
assert.match(guilds, new RegExp(`^zebra \\(${seed.OTHER_GUILD}\\)`, 'm'));
assert.doesNotMatch(guilds, new RegExp(seed.ALT_GUILD));

const guild = await read('get_guild', { guildId: seed.GUILD });
assert.match(guild, /^birds$/m);
assert.match(guild, new RegExp(`^rules channel: #general \\(${seed.GENERAL}\\)$`, 'm'));
assert.match(guild, new RegExp(`^mods \\(${seed.MODS}\\) \\[shown separately\\]$`, 'm'));

const channels = await read('list_channels', { guildId: seed.GUILD });
assert.match(channels, new RegExp(`#general \\(${seed.GENERAL}\\): anything goes`));
assert.match(channels, /#mod-only/);
assert.match(channels, /#member-only .*\[age-restricted\]/);
assert.doesNotMatch(channels, /#hidden/, "channels the user can't see should be left out");

const dms = await read('list_channels');
assert.match(dms, new RegExp(`\\(${seed.DM}\\), user ${seed.ALICE}`));
assert.match(dms, new RegExp(`trio \\(${seed.GROUP}\\), group of 3`));

const general = await read('get_messages', { channelId: seed.GENERAL });
console.log(general);
for (const n of [9001, 9002, 9003, 9004]) {
	assert.ok(general.includes(seed.id(n)), `message ${n} should be there`);
}
assert.match(general, /^ {2}line one\n {2}line two$/m);
assert.match(general, new RegExp(`↳ reply to ${seed.id(9001)}`));
assert.match(general, /\[embed\] Docs \| an embed for /);
assert.match(general, /\[reactions\] 👍 2/);
assert.match(
	general,
	new RegExp(
		`\\[forwarded from message 43 in #square \\(${seed.SQUARE}\\) in Commons\\]\\n {4}forwarded text`,
	),
);
assert.match(general, /\(blocked user\)/, 'Bob is blocked');
assert.match(general, /^#general in Aviary: /);
assert.match(general, /\[attachment\] notes\.txt text\/plain, 2\.0 KB$/m, 'links are left to get_media');

const older = await read('get_messages', { channelId: seed.GENERAL, before: seed.id(9003) });
assert.ok(older.includes(seed.id(9002)) && !older.includes(seed.id(9003)));

// what the tools see is what Discord has now, not only what Phoenix cached
const { id: fresh } = await discord.as('alice', 'POST', `/channels/${seed.GENERAL}/messages`, {
	content: 'fresh 🌰',
});
assert.match(
	await read('get_messages', { channelId: seed.GENERAL }),
	new RegExp(`${fresh} .*\\n {2}fresh 🌰`),
);

const media = await call('get_media', { channelId: seed.GENERAL, messageId: seed.id(9003) });
assert.ok(!media.isError, media.text);
console.log(media.text);
const images = media.content.filter((block) => block.type === 'image');
assert.ok(images.length >= 1, 'cat.png should come as an image');
assert.match(media.text, /clip.*saved to \//);
assert.match(media.text, /notes\.txt.*saved to \//);
assert.match(media.text, /foreign.*failed: expected a Discord CDN URL/);

const search = await read('search_messages', { guildId: seed.GUILD, content: 'hello' });
assert.match(search, /^1 result/);
assert.ok(search.includes(seed.id(9001)));
const pastEnd = await call('search_messages', { guildId: seed.GUILD, content: 'hello', page: 3 });
assert.ok(pastEnd.isError);
assert.match(pastEnd.text, /Page 3 is past the last page of 1 result; the last page is 1/);

const threads = await read('list_threads', { channelId: seed.FORUM });
assert.match(threads, new RegExp(`\\(${seed.POST}\\), 1 reply,`), "a post's opening message isn't a reply");

// a user's ID stands for the DM with them
assert.match(await read('get_messages', { channelId: seed.ALICE }), new RegExp(`^@\\S+ \\(${seed.DM}\\): `));
const noDm = await call('get_messages', { channelId: seed.CAROL });
assert.ok(noDm.isError);
assert.match(noDm.text, /is the user @carol, who you have no DM with/);
const unknown = await call('get_messages', { channelId: '1234' });
assert.ok(unknown.isError);
assert.match(unknown.text, /^1234 isn't a channel Discord has loaded; use list_channels: .*Unknown Channel/);

const alice = await read('get_user', { userId: seed.ALICE, guildId: seed.GUILD });
assert.match(alice, /@alice/);
assert.match(alice, /^in Aviary:\n {2}nickname: Ali$/m);
assert.match(await read('get_user', { userId: seed.BOB }), /^relationship: blocked$/m);

// #endregion

// #region reading as the account in the background

assert.match(await read('select_instance', { id: altId }), new RegExp(`^Selected ${altId}: .*@alt`));
const altGuilds = await read('list_guilds');
assert.match(altGuilds, new RegExp(seed.ALT_GUILD));
assert.doesNotMatch(altGuilds, new RegExp(seed.GUILD));
const altDm = await read('get_messages', { channelId: seed.ALT_DM });
assert.match(altDm, /message/);

// #endregion

// #region what reached Discord

const traffic = (await discord.traffic()).filter((e) => e.kind === 'http') as HttpEntry[];
const byAcorn = traffic.filter(
	(e) => e.query.includes('limit=30') || e.path.includes('/search') || e.path.endsWith('/profile'),
);
assert.ok(byAcorn.length >= 5);
assert.ok(
	byAcorn.every((e) => e.method === 'GET'),
	'acorn should only send GETs',
);
assert.ok(
	byAcorn.some((e) => e.account === 'me' && e.path === `/api/v9/channels/${seed.GENERAL}/messages`),
	'reads should go out as the account in front',
);
assert.ok(
	byAcorn.some((e) => e.account === 'alt' && e.path === `/api/v9/channels/${seed.ALT_DM}/messages`),
	'reads should go out as the account in the background after selecting it',
);
assert.ok(!byAcorn.some((e) => e.account === 'me' && e.path.includes(seed.ALT_DM)));

// acorn's requests should be indistinguishable from Phoenix's own
const ours = byAcorn.find((e) => e.account === 'me')!;
const byPhoenix = traffic.find(
	(e) => e.account === 'me' && e.path === '/api/v9/users/@me/affinities/guilds',
)!;
const withoutPath = ({ headers }: HttpEntry) => headers.filter(([name]) => name !== ':path');
assert.deepEqual(withoutPath(ours), withoutPath(byPhoenix));
assert.ok(ours.headers[0][0].startsWith(':'), 'it should use HTTP/2');
const phoenixsConnections = traffic.flatMap((e) =>
	e.account === 'me' && e.path.endsWith('/science') ? [e.connection] : [],
);
assert.ok(phoenixsConnections.includes(ours.connection), "it should share Phoenix's connection");

// Phoenix seldom sends requests for an account in the background, so acorn has to find what's the account's own
const identified = (await discord.traffic()).filter(
	(e) => e.kind === 'gateway' && e.direction === 'received' && e.op === 2,
);
const describeClient = (entry: HttpEntry) => {
	const [, properties] = entry.headers.find(([name]) => name === 'x-super-properties')!;
	return JSON.parse(Buffer.from(properties, 'base64').toString()) as Record<string, unknown>;
};
const clients = ['me', 'alt'].map((account) => {
	const signatures = identified
		.filter((e) => e.account === account)
		.map((e: any) => e.data.properties.launch_signature);
	const client = describeClient(byAcorn.find((e) => e.account === account)!);
	assert.ok(signatures.includes(client.launch_signature), `${account} should have its own signature`);
	return client;
});
assert.notEqual(clients[0].launch_signature, clients[1].launch_signature);
// besides its signature, what's the account's own is whether it's in front
const OWN = new Set(['launch_signature', 'client_heartbeat_session_id', 'client_app_state']);
const shared = (client: Record<string, unknown>) => Object.entries(client).filter(([key]) => !OWN.has(key));
assert.deepEqual(shared(clients[0]), shared(clients[1]));

// libacorn.so spaces an account's requests a second apart
await read('select_instance', {});
const start = performance.now();
await Promise.all([
	read('get_messages', { channelId: seed.GENERAL }),
	read('get_messages', { channelId: seed.GENERAL, before: seed.id(9002) }),
]);
assert.ok(performance.now() - start > 1_000, 'two requests as one account should be a second apart');

// #endregion

// #region restarting

// Phoenix restarts via a waiter process that spawns the next Phoenix; acorn must pass through the waiter and claim
// only the new client
if (process.platform === 'linux') {
	const sockets = () => fs.readdirSync(`${XDG_RUNTIME_DIR}/acorn`).filter((name) => name.endsWith('.sock'));
	const before = sockets();
	const ui = openUi();
	await ui.click({ role: 'button', name: 'User Settings' });
	await ui.focus({ role: 'link', name: 'Voice & Video' });
	await ui.press('Return');
	await ui.click({ role: 'button', name: 'Show Diagnostic Settings' });
	// toggling Debug Logging prompts to restart
	await ui.click({ role: 'toggle button', name: 'Debug Logging' });
	await ui.click({ role: 'button', id: 'dialog-confirm' });
	ui.close();

	const started = new Set<string>();
	const collect = () => {
		for (const socket of sockets().filter((name) => !before.includes(name))) {
			started.add(socket);
		}
		return started.size > 0;
	};
	await until('the restarted client to run acorn', collect, 60_000);
	await until(
		'both accounts to connect again',
		async () => (await discord.isConnected('me')) && (await discord.isConnected('alt')),
	);
	await until('both accounts in list_instances after the restart', async () => {
		instances = last = await read('list_instances');
		return instances.includes(seed.ME) && instances.includes(seed.ALT);
	});
	collect();
	assert.equal(started.size, 1, `only the restarted client should run acorn, but ${[...started]} did`);
	assert.match(await read('list_guilds'), new RegExp(seed.GUILD));
	assert.ok((await read('get_messages', { channelId: seed.GENERAL })).includes(seed.id(9001)));
}

// #endregion

await server.end();
console.log('ok');
process.exit(0);
