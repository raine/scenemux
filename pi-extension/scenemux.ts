/**
 * scenemux's extension for pi, loaded by the scenemux app for the agent
 * in a scene window's chat. It talks to the window over the Unix socket in
 * SCENEMUX_BRIDGE: one newline-terminated JSON request per connection,
 * answered with one JSON value.
 *
 * - The `frame` tool renders a frame of the scene, as the app's
 *   in-process tool does for Claude Code.
 * - After each tool call, errors the scene raised since the agent last
 *   heard are added to the tool's result.
 * - Before pi settles, errors the agent hasn't been told about make it
 *   continue once with them.
 *
 * Without SCENEMUX_BRIDGE the extension does nothing.
 */
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { Type } from "@earendil-works/pi-ai";
import { connect } from "node:net";

const SOCKET = process.env.SCENEMUX_BRIDGE;

function ask(request: object, signal?: AbortSignal): Promise<any> {
	return new Promise((resolve, reject) => {
		const socket = connect(SOCKET as string);
		let reply = "";
		const abort = () => {
			socket.destroy();
			reject(new Error("aborted"));
		};
		signal?.addEventListener("abort", abort, { once: true });
		socket.setEncoding("utf8");
		socket.on("connect", () => socket.write(`${JSON.stringify(request)}\n`));
		socket.on("data", (chunk) => {
			reply += chunk;
		});
		socket.on("end", () => {
			signal?.removeEventListener("abort", abort);
			try {
				resolve(JSON.parse(reply));
			} catch (err) {
				reject(err);
			}
		});
		socket.on("error", (err) => {
			signal?.removeEventListener("abort", abort);
			reject(err);
		});
	});
}

export default function scenemux(pi: ExtensionAPI) {
	if (!SOCKET) return;

	pi.registerTool({
		name: "frame",
		label: "Frame",
		description:
			"Render one frame of the scene open in the scenemux app and look at it, exactly as the " +
			"video render draws it. Pass `t` in seconds; pass `region` ({x, y, w, h} in the " +
			"1920×1080 frame's CSS pixels) to see that part at 2x, for small text and fine detail. " +
			"The user's player stays where it is and offers to jump to that time. Renders the files " +
			"as they are on disk, after " +
			"the app has loaded your latest edits; reports scene errors and load failures instead " +
			"of a stale frame.",
		promptSnippet: "frame: render a frame of the scene (t in seconds, optional region) and look at it",
		parameters: Type.Object({
			t: Type.Number({ minimum: 0, description: "Scene time in seconds." }),
			region: Type.Optional(
				Type.Object(
					{
						x: Type.Number(),
						y: Type.Number(),
						w: Type.Number({ exclusiveMinimum: 0 }),
						h: Type.Number({ exclusiveMinimum: 0 }),
					},
					{ description: "A rectangle of the 1920×1080 frame to look at closely." },
				),
			),
		}),
		async execute(_id, params, signal) {
			const reply = await ask({ op: "frame", args: params }, signal);
			return { content: reply.content, details: {}, isError: reply.isError === true };
		},
	});

	pi.on("tool_result", async (event, ctx) => {
		const reply = await ask({ op: "tool_result", tool: event.toolName }, ctx.signal);
		if (!reply.context) return;
		return { content: [...event.content, { type: "text", text: reply.context }] };
	});

	// Whether this run already continued for errors; a second continuation
	// could loop.
	let continued = false;
	pi.on("agent_settled", () => {
		continued = false;
	});
	pi.on("agent_before_settle", async (event, ctx) => {
		const reply = await ask({ op: "before_settle", active: continued }, ctx.signal);
		if (!reply.block) return;
		continued = true;
		return {
			entries: [
				...event.entries,
				{ type: "custom_message", customType: "scenemux-errors", content: reply.block, display: true },
			],
			continue: true,
		};
	});
}
