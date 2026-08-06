/**
 * yy-media — image & video generation through the yy.dbh.baidu-int.com relay.
 *
 * Registers two LLM-callable tools:
 *   - generate_image: text-to-image and image-to-image (Seedream / Qwen-Image / Z-Image / Gemini image)
 *   - generate_video: text-to-video and first/last-frame video (Seedance, async task + polling)
 *
 * Credentials and base URL are read from ~/.pi/agent/models.json (provider "yy-openai",
 * falling back to any yy-* provider). Override with env YY_MEDIA_BASE_URL / YY_MEDIA_API_KEY.
 * Output directory: env YY_MEDIA_DIR, else <cwd>/.pi/media.
 *
 * Video routing: the relay's Volcengine video adaptor currently drops the prompt, so video tasks
 * fail upstream with "missing `content` parameter". Set YY_MEDIA_VIDEO_BASE_URL (plus optional
 * YY_MEDIA_VIDEO_API_KEY) to a direct Ark endpoint such as https://ark.cn-beijing.volces.com/api/v3
 * to use Ark's native task paths instead.
 */

import { readFile, mkdir, writeFile } from "node:fs/promises";
import { homedir } from "node:os";
import { basename, dirname, extname, isAbsolute, join, resolve } from "node:path";
import { StringEnum } from "@earendil-works/pi-ai";
import type { ExtensionAPI, ExtensionCommandContext, ExtensionContext } from "@earendil-works/pi-coding-agent";
import { resizeImage } from "@earendil-works/pi-coding-agent";
import { Text } from "@earendil-works/pi-tui";
import { Type } from "typebox";

// ---------------------------------------------------------------- model routes

type ImageRoute = "openai-images" | "gemini-images";

const IMAGE_MODELS: Record<string, { route: ImageRoute; note: string }> = {
	"doubao-seedream-4-0-250828": { route: "openai-images", note: "Seedream 4.0, text+image edit, fast" },
	"doubao-seedream-5-0-260128": { route: "openai-images", note: "Seedream 5.0, highest fidelity" },
	"qwen-image-2.0": { route: "openai-images", note: "Qwen-Image 2.0, strong Chinese text rendering" },
	"qwen-image": { route: "openai-images", note: "Qwen-Image 1.x" },
	"z-image-turbo": { route: "openai-images", note: "Z-Image Turbo, cheapest/fastest" },
	"gemini-3-pro-image": { route: "gemini-images", note: "Gemini 3 Pro Image (Nano Banana Pro)" },
	"gemini-3.1-flash-image": { route: "gemini-images", note: "Gemini 3.1 Flash Image" },
	"gemini-2.5-flash-image": { route: "gemini-images", note: "Gemini 2.5 Flash Image" },
};

const VIDEO_MODELS = ["doubao-seedance-2-0-260128", "doubao-seedance-1-0-pro-250528"] as const;

const DEFAULT_IMAGE_MODEL = "doubao-seedream-4-0-250828";
const DEFAULT_VIDEO_MODEL = "doubao-seedance-2-0-260128";

// Keep the model-facing copy small; the full-resolution file stays on disk.
const MODEL_IMAGE_MAX_DIM = 1568;
const MODEL_IMAGE_MAX_BYTES = 3_000_000;

// ------------------------------------------------------------------- utilities

interface RelayConfig {
	baseUrl: string;
	apiKey: string;
}

interface VideoEndpoint {
	createUrl: string;
	statusUrl: (taskId: string) => string;
	apiKey: string;
	/** True when talking to Ark directly rather than through the relay. */
	ark: boolean;
}

function videoEndpoint(cfg: RelayConfig): VideoEndpoint {
	const override = process.env.YY_MEDIA_VIDEO_BASE_URL?.replace(/\/$/, "");
	const apiKey = process.env.YY_MEDIA_VIDEO_API_KEY ?? cfg.apiKey;
	if (override) {
		// Ark native: POST {base}/contents/generations/tasks, GET .../tasks/{id}
		return {
			createUrl: `${override}/contents/generations/tasks`,
			statusUrl: (id) => `${override}/contents/generations/tasks/${encodeURIComponent(id)}`,
			apiKey,
			ark: true,
		};
	}
	return {
		createUrl: `${cfg.baseUrl}/v1/videos`,
		statusUrl: (id) => `${cfg.baseUrl}/v1/videos/${encodeURIComponent(id)}`,
		apiKey,
		ark: false,
	};
}

function resolveConfigValue(raw: unknown): string | undefined {
	if (typeof raw !== "string" || raw.length === 0) return undefined;
	if (raw.startsWith("$")) {
		const name = raw.startsWith("${") ? raw.slice(2, -1) : raw.slice(1);
		return process.env[name];
	}
	// "!command" style values are intentionally not executed here.
	if (raw.startsWith("!")) return undefined;
	return raw;
}

let cachedConfig: RelayConfig | undefined;

async function loadConfig(): Promise<RelayConfig> {
	if (cachedConfig) return cachedConfig;

	let baseUrl = process.env.YY_MEDIA_BASE_URL;
	let apiKey = process.env.YY_MEDIA_API_KEY;

	if (!baseUrl || !apiKey) {
		try {
			const text = await readFile(join(homedir(), ".pi", "agent", "models.json"), "utf8");
			const parsed = JSON.parse(text) as {
				providers?: Record<string, { baseUrl?: string; apiKey?: string }>;
			};
			const providers = parsed.providers ?? {};
			const names = ["yy-openai", "yy-anthropic", "yy-gemini", "yy-cursor", ...Object.keys(providers)];
			for (const name of names) {
				const provider = providers[name];
				if (!provider) continue;
				const key = resolveConfigValue(provider.apiKey);
				const url = resolveConfigValue(provider.baseUrl);
				if (!apiKey && key) apiKey = key;
				// Normalize to the API root: strip /v1, /v1beta suffixes.
				if (!baseUrl && url) baseUrl = url.replace(/\/(v1beta|v1)\/?$/, "");
				if (apiKey && baseUrl) break;
			}
		} catch {
			// fall through to the error below
		}
	}

	if (!baseUrl || !apiKey) {
		throw new Error(
			"yy-media: no relay credentials found. Set YY_MEDIA_BASE_URL and YY_MEDIA_API_KEY, " +
				"or configure a yy-* provider in ~/.pi/agent/models.json.",
		);
	}

	cachedConfig = { baseUrl: baseUrl.replace(/\/$/, ""), apiKey };
	return cachedConfig;
}

function mediaDir(ctx: ExtensionContext): string {
	const configured = process.env.YY_MEDIA_DIR;
	if (configured) return isAbsolute(configured) ? configured : resolve(ctx.cwd, configured);
	return join(ctx.cwd, ".pi", "media");
}

function slug(prompt: string): string {
	const cleaned = prompt
		.toLowerCase()
		.replace(/[^a-z0-9\u4e00-\u9fa5]+/g, "-")
		.replace(/^-+|-+$/g, "")
		.slice(0, 40);
	return cleaned || "media";
}

function stamp(): string {
	return new Date().toISOString().replace(/[-:]/g, "").replace(/\..+$/, "").replace("T", "-");
}

function extensionFor(mimeType: string, fallback: string): string {
	const map: Record<string, string> = {
		"image/png": ".png",
		"image/jpeg": ".jpg",
		"image/webp": ".webp",
		"video/mp4": ".mp4",
		"video/quicktime": ".mov",
	};
	return map[mimeType] ?? fallback;
}

async function targetPath(
	ctx: ExtensionContext,
	outputPath: string | undefined,
	prompt: string,
	mimeType: string,
	fallbackExt: string,
): Promise<string> {
	const ext = extensionFor(mimeType, fallbackExt);
	const path = outputPath
		? resolve(ctx.cwd, outputPath.replace(/^@/, ""))
		: join(mediaDir(ctx), `${stamp()}-${slug(prompt)}${ext}`);
	await mkdir(dirname(path), { recursive: true });
	return path;
}

async function fetchJson(
	url: string,
	init: RequestInit,
	signal: AbortSignal | undefined,
	label: string,
): Promise<any> {
	const response = await fetch(url, { ...init, signal });
	const text = await response.text();
	let body: any;
	try {
		body = JSON.parse(text);
	} catch {
		throw new Error(`${label}: non-JSON response (HTTP ${response.status}): ${text.slice(0, 300)}`);
	}
	const message = body?.error?.message ?? body?.message;
	if (!response.ok || (message && body?.code)) {
		throw new Error(`${label}: HTTP ${response.status} ${typeof message === "string" ? message : text.slice(0, 300)}`);
	}
	if (message && !body?.data && !body?.candidates && !body?.id) {
		throw new Error(`${label}: ${message}`);
	}
	return body;
}

/** Load a local path or remote URL as raw bytes plus a mime type. */
async function loadAsset(
	ref: string,
	ctx: ExtensionContext,
	signal: AbortSignal | undefined,
): Promise<{ bytes: Uint8Array; mimeType: string; name: string }> {
	if (/^https?:\/\//.test(ref)) {
		const response = await fetch(ref, { signal });
		if (!response.ok) throw new Error(`failed to download ${ref}: HTTP ${response.status}`);
		const bytes = new Uint8Array(await response.arrayBuffer());
		const mimeType = response.headers.get("content-type")?.split(";")[0] ?? "image/png";
		return { bytes, mimeType, name: basename(new URL(ref).pathname) || "input.png" };
	}
	const path = resolve(ctx.cwd, ref.replace(/^@/, ""));
	const bytes = new Uint8Array(await readFile(path));
	const ext = extname(path).toLowerCase();
	const mimeType =
		ext === ".jpg" || ext === ".jpeg"
			? "image/jpeg"
			: ext === ".webp"
				? "image/webp"
				: ext === ".gif"
					? "image/gif"
					: "image/png";
	return { bytes, mimeType, name: basename(path) };
}

function toBase64(bytes: Uint8Array): string {
	return Buffer.from(bytes).toString("base64");
}

// -------------------------------------------------------------- image backends

interface GeneratedImage {
	bytes: Uint8Array;
	mimeType: string;
	sourceUrl?: string;
	revisedPrompt?: string;
}

async function generateViaGemini(
	cfg: RelayConfig,
	model: string,
	prompt: string,
	inputs: Array<{ bytes: Uint8Array; mimeType: string }>,
	signal: AbortSignal | undefined,
): Promise<GeneratedImage> {
	const parts: any[] = [{ text: prompt }];
	for (const input of inputs) {
		parts.push({ inlineData: { mimeType: input.mimeType, data: toBase64(input.bytes) } });
	}
	const body = await fetchJson(
		`${cfg.baseUrl}/v1beta/models/${encodeURIComponent(model)}:generateContent`,
		{
			method: "POST",
			headers: { "content-type": "application/json", "x-goog-api-key": cfg.apiKey },
			body: JSON.stringify({
				contents: [{ role: "user", parts }],
				generationConfig: { responseModalities: ["IMAGE"] },
			}),
		},
		signal,
		`gemini image (${model})`,
	);

	const candidateParts: any[] = body?.candidates?.[0]?.content?.parts ?? [];
	const inline = candidateParts.find((part) => part?.inlineData?.data);
	if (!inline) {
		const text = candidateParts.find((part) => typeof part?.text === "string")?.text;
		throw new Error(`gemini image (${model}) returned no image${text ? `: ${text.slice(0, 200)}` : ""}`);
	}
	return {
		bytes: new Uint8Array(Buffer.from(inline.inlineData.data, "base64")),
		mimeType: inline.inlineData.mimeType ?? "image/png",
	};
}

async function generateViaOpenAIImages(
	cfg: RelayConfig,
	model: string,
	prompt: string,
	inputs: Array<{ bytes: Uint8Array; mimeType: string; name: string }>,
	size: string | undefined,
	signal: AbortSignal | undefined,
): Promise<GeneratedImage> {
	let body: any;
	if (inputs.length > 0) {
		// Image editing / reference images use the multipart edits endpoint.
		const form = new FormData();
		form.set("model", model);
		form.set("prompt", prompt);
		if (size) form.set("size", size);
		for (const input of inputs) {
			form.append("image", new Blob([input.bytes as unknown as BlobPart], { type: input.mimeType }), input.name);
		}
		body = await fetchJson(
			`${cfg.baseUrl}/v1/images/edits`,
			{ method: "POST", headers: { authorization: `Bearer ${cfg.apiKey}` }, body: form },
			signal,
			`image edit (${model})`,
		);
	} else {
		body = await fetchJson(
			`${cfg.baseUrl}/v1/images/generations`,
			{
				method: "POST",
				headers: { "content-type": "application/json", authorization: `Bearer ${cfg.apiKey}` },
				body: JSON.stringify({ model, prompt, n: 1, ...(size ? { size } : {}) }),
			},
			signal,
			`image generation (${model})`,
		);
	}

	const first = body?.data?.[0];
	if (!first) throw new Error(`image generation (${model}) returned no data`);

	if (typeof first.b64_json === "string" && first.b64_json.length > 0) {
		return {
			bytes: new Uint8Array(Buffer.from(first.b64_json, "base64")),
			mimeType: "image/png",
			revisedPrompt: first.revised_prompt,
		};
	}
	if (typeof first.url !== "string" || first.url.length === 0) {
		throw new Error(`image generation (${model}) returned neither url nor b64_json`);
	}
	const download = await fetch(first.url, { signal });
	if (!download.ok) throw new Error(`failed to download generated image: HTTP ${download.status}`);
	return {
		bytes: new Uint8Array(await download.arrayBuffer()),
		mimeType: download.headers.get("content-type")?.split(";")[0] ?? "image/png",
		sourceUrl: first.url,
		revisedPrompt: first.revised_prompt,
	};
}

// -------------------------------------------------------------- video backends

interface VideoTask {
	id: string;
	status: string;
	url?: string;
	raw: any;
}

function readVideoTask(body: any): VideoTask {
	const data = body?.data ?? body;
	const status = String(data?.status ?? data?.state ?? "unknown").toLowerCase();
	const url =
		data?.content?.video_url ??
		data?.video_url ??
		data?.url ??
		data?.output?.[0]?.url ??
		data?.data?.[0]?.url ??
		undefined;
	return { id: String(data?.id ?? data?.task_id ?? ""), status, url, raw: data };
}

async function createVideoTask(
	endpoint: VideoEndpoint,
	model: string,
	prompt: string,
	frames: Array<{ url: string; role: "first_frame" | "last_frame" | "reference_image" }>,
	params: { duration?: number; resolution?: string; ratio?: string; generateAudio?: boolean },
	signal: AbortSignal | undefined,
): Promise<VideoTask> {
	// Ark-native shape (content[]) plus flat aliases, so the request works whether the
	// relay forwards the body verbatim or maps flat fields itself.
	const content: any[] = [{ type: "text", text: prompt }];
	for (const frame of frames) {
		content.push({ type: "image_url", image_url: { url: frame.url }, url: frame.url, role: frame.role });
	}
	const payload: Record<string, unknown> = {
		model,
		content,
		...(endpoint.ark ? {} : { prompt }),
		...(params.duration
			? { duration: params.duration, ...(endpoint.ark ? {} : { seconds: String(params.duration) }) }
			: {}),
		...(params.resolution ? { resolution: params.resolution } : {}),
		...(params.ratio ? { ratio: params.ratio } : {}),
		...(params.generateAudio !== undefined ? { generate_audio: params.generateAudio } : {}),
	};

	let body: any;
	try {
		body = await fetchJson(
			endpoint.createUrl,
			{
				method: "POST",
				headers: { "content-type": "application/json", authorization: `Bearer ${endpoint.apiKey}` },
				body: JSON.stringify(payload),
			},
			signal,
			`video task (${model})`,
		);
	} catch (error) {
		const message = error instanceof Error ? error.message : String(error);
		if (!endpoint.ark && (message.includes("missing `content`") || message.includes("MissingParameter"))) {
			throw new Error(
				`video task (${model}) rejected upstream: the relay drops the prompt when calling the Volcengine ` +
					`task API, so no video model on this gateway can be started right now (upstream reports a missing ` +
					`\`content\` parameter regardless of request shape). Set YY_MEDIA_VIDEO_BASE_URL to a direct Ark ` +
					`endpoint (https://ark.cn-beijing.volces.com/api/v3) plus YY_MEDIA_VIDEO_API_KEY to use this tool, ` +
					`or ask the relay owner to fix its video adaptor. Raw error: ${message}`,
			);
		}
		throw error;
	}

	const task = readVideoTask(body);
	if (!task.id) throw new Error(`video task (${model}) returned no task id: ${JSON.stringify(body).slice(0, 300)}`);
	return task;
}

async function pollVideoTask(
	endpoint: VideoEndpoint,
	taskId: string,
	timeoutMs: number,
	signal: AbortSignal | undefined,
	onTick: (status: string, elapsedMs: number) => void,
): Promise<VideoTask> {
	const started = Date.now();
	let delay = 3000;
	for (;;) {
		if (signal?.aborted) throw new Error("cancelled");
		const elapsed = Date.now() - started;
		if (elapsed > timeoutMs) throw new Error(`video task ${taskId} did not finish within ${Math.round(timeoutMs / 1000)}s`);

		const body = await fetchJson(
			endpoint.statusUrl(taskId),
			{ method: "GET", headers: { authorization: `Bearer ${endpoint.apiKey}` } },
			signal,
			`video task status (${taskId})`,
		);
		const task = readVideoTask(body);
		onTick(task.status, elapsed);

		if (["succeeded", "success", "completed", "done"].includes(task.status)) return task;
		if (["failed", "error", "cancelled", "canceled", "expired"].includes(task.status)) {
			throw new Error(`video task ${taskId} ${task.status}: ${JSON.stringify(task.raw).slice(0, 300)}`);
		}

		await new Promise((done) => setTimeout(done, delay));
		delay = Math.min(delay * 1.3, 10_000);
	}
}

// ------------------------------------------------------------------- extension

interface MediaDetails {
	kind: "image" | "video";
	model: string;
	path?: string;
	bytes?: number;
	dimensions?: string;
	elapsedMs?: number;
	status?: string;
	sourceUrl?: string;
	error?: string;
}

export default function yyMediaExtension(pi: ExtensionAPI) {
	pi.registerTool<any, MediaDetails>({
		name: "generate_image",
		label: "Generate Image",
		description:
			"Generate or edit an image with the yy relay's image models and save it to disk. " +
			"Pass `images` (local paths or URLs) to edit or use reference images. " +
			"Returns the saved file path and attaches a downscaled copy of the result for inspection.\n" +
			Object.entries(IMAGE_MODELS)
				.map(([id, meta]) => `  - ${id}: ${meta.note}`)
				.join("\n"),
		promptSnippet: "Generate or edit images (Seedream / Qwen-Image / Z-Image / Gemini image) and save them to disk",
		promptGuidelines: [
			"Use generate_image when the user asks to create, draw, render, or edit an image; do not hand-write SVG or ASCII art instead.",
			"Pass existing files or URLs in generate_image's `images` argument when the user wants an edit, variation, or style transfer of specific artwork.",
		],
		parameters: Type.Object({
			prompt: Type.String({ description: "Image description. Be specific about subject, style, composition, and text." }),
			model: Type.Optional(
				StringEnum(Object.keys(IMAGE_MODELS) as [string, ...string[]], {
					description: `Image model. Default ${DEFAULT_IMAGE_MODEL}.`,
				}),
			),
			images: Type.Optional(
				Type.Array(Type.String(), {
					description: "Input images (local paths relative to cwd, or http(s) URLs) for editing or reference.",
				}),
			),
			size: Type.Optional(Type.String({ description: 'Output size, e.g. "1024x1024" or "2K". Model dependent.' })),
			outputPath: Type.Optional(Type.String({ description: "Where to save the image. Default .pi/media/<timestamp>-<slug>.png" })),
			attachResult: Type.Optional(
				Type.Boolean({ description: "Attach the generated image to the conversation for inspection. Default true." }),
			),
		}),
		async execute(_toolCallId, params, signal, onUpdate, ctx) {
			const cfg = await loadConfig();
			const model = params.model ?? DEFAULT_IMAGE_MODEL;
			const route = IMAGE_MODELS[model]?.route;
			if (!route) throw new Error(`unknown image model: ${model}`);

			const started = Date.now();
			onUpdate?.({
				content: [{ type: "text", text: `Generating with ${model}...` }],
				details: { kind: "image", model },
			});

			const refs = params.images ?? [];
			const inputs = [];
			for (const ref of refs) inputs.push(await loadAsset(ref, ctx, signal));

			const generated =
				route === "gemini-images"
					? await generateViaGemini(cfg, model, params.prompt, inputs, signal)
					: await generateViaOpenAIImages(cfg, model, params.prompt, inputs, params.size, signal);

			const path = await targetPath(ctx, params.outputPath, params.prompt, generated.mimeType, ".png");
			await writeFile(path, generated.bytes);

			const elapsedMs = Date.now() - started;
			const details: MediaDetails = {
				kind: "image",
				model,
				path,
				bytes: generated.bytes.byteLength,
				elapsedMs,
				sourceUrl: generated.sourceUrl,
			};

			const lines = [
				`Saved ${model} image to ${path} (${(generated.bytes.byteLength / 1024).toFixed(0)} KB, ${(elapsedMs / 1000).toFixed(1)}s)`,
			];
			if (generated.revisedPrompt && generated.revisedPrompt !== params.prompt) {
				lines.push(`Revised prompt: ${generated.revisedPrompt}`);
			}

			const content: any[] = [];
			if (params.attachResult !== false) {
				const resized = await resizeImage(generated.bytes, generated.mimeType, {
					maxWidth: MODEL_IMAGE_MAX_DIM,
					maxHeight: MODEL_IMAGE_MAX_DIM,
					maxBytes: MODEL_IMAGE_MAX_BYTES,
				});
				if (resized) {
					details.dimensions = `${resized.originalWidth}x${resized.originalHeight}`;
					lines.push(`Original size: ${resized.originalWidth}x${resized.originalHeight}px`);
					content.push({ type: "text", text: lines.join("\n") });
					content.push({ type: "image", data: resized.data, mimeType: resized.mimeType });
				} else {
					lines.push("(image could not be downscaled for inspection; read the file if needed)");
					content.push({ type: "text", text: lines.join("\n") });
				}
			} else {
				content.push({ type: "text", text: lines.join("\n") });
			}

			return { content, details };
		},
		renderResult(result, _options, theme) {
			const details = result.details;
			if (details?.error) return new Text(theme.fg("error", `✗ ${details.error}`), 0, 0);
			if (!details?.path) return new Text(theme.fg("warning", details?.model ? `Generating (${details.model})...` : "Working..."), 0, 0);
			const size = details.bytes ? ` ${(details.bytes / 1024).toFixed(0)}KB` : "";
			const dims = details.dimensions ? ` ${details.dimensions}` : "";
			const secs = details.elapsedMs ? ` ${(details.elapsedMs / 1000).toFixed(1)}s` : "";
			return new Text(`${theme.fg("success", "✓")} ${details.path}${theme.fg("dim", `${dims}${size}${secs}`)}`, 0, 0);
		},
	});

	pi.registerTool<any, MediaDetails>({
		name: "generate_video",
		label: "Generate Video",
		description:
			"Generate a video with the yy relay's Seedance models (async task, polls until done) and save it to disk. " +
			"Supports text-to-video and first/last-frame guidance via `firstFrame`/`lastFrame` (local paths are not accepted; " +
			"pass http(s) URLs the upstream model can fetch). Videos are not attached to the conversation; only the path is returned.",
		promptSnippet: "Generate videos with Seedance (async, saves an mp4 to disk)",
		promptGuidelines: [
			"Use generate_video only when the user explicitly asks for a video or animation clip; it takes minutes and costs far more than generate_image.",
		],
		parameters: Type.Object({
			prompt: Type.String({ description: "Shot description. Include camera movement, subject action, style, and pacing." }),
			model: Type.Optional(StringEnum(VIDEO_MODELS as unknown as [string, ...string[]], { description: `Default ${DEFAULT_VIDEO_MODEL}.` })),
			firstFrame: Type.Optional(Type.String({ description: "http(s) URL of the first frame image." })),
			lastFrame: Type.Optional(Type.String({ description: "http(s) URL of the last frame image." })),
			duration: Type.Optional(Type.Number({ description: "Clip length in seconds (Seedance 2.0: 4-15)." })),
			resolution: Type.Optional(StringEnum(["480p", "720p", "1080p"] as const)),
			ratio: Type.Optional(StringEnum(["16:9", "9:16", "1:1", "4:3", "3:4", "21:9", "adaptive"] as const)),
			generateAudio: Type.Optional(Type.Boolean({ description: "Generate native audio (Seedance 2.0)." })),
			outputPath: Type.Optional(Type.String({ description: "Where to save the mp4. Default .pi/media/<timestamp>-<slug>.mp4" })),
			timeoutSeconds: Type.Optional(Type.Number({ description: "Polling timeout. Default 600." })),
		}),
		async execute(_toolCallId, params, signal, onUpdate, ctx) {
			const cfg = await loadConfig();
			const endpoint = videoEndpoint(cfg);
			const model = params.model ?? DEFAULT_VIDEO_MODEL;
			const started = Date.now();

			const frames: Array<{ url: string; role: "first_frame" | "last_frame" }> = [];
			if (params.firstFrame) frames.push({ url: params.firstFrame, role: "first_frame" });
			if (params.lastFrame) frames.push({ url: params.lastFrame, role: "last_frame" });
			for (const frame of frames) {
				if (!/^https?:\/\//.test(frame.url)) {
					throw new Error(`generate_video needs an http(s) URL for ${frame.role}, got: ${frame.url}`);
				}
			}

			onUpdate?.({ content: [{ type: "text", text: `Submitting ${model} task...` }], details: { kind: "video", model } });

			const task = await createVideoTask(
				endpoint,
				model,
				params.prompt,
				frames,
				{
					duration: params.duration,
					resolution: params.resolution,
					ratio: params.ratio,
					generateAudio: params.generateAudio,
				},
				signal,
			);

			const finished = await pollVideoTask(
				endpoint,
				task.id,
				(params.timeoutSeconds ?? 600) * 1000,
				signal,
				(status, elapsed) => {
					onUpdate?.({
						content: [{ type: "text", text: `Task ${task.id}: ${status} (${(elapsed / 1000).toFixed(0)}s)` }],
						details: { kind: "video", model, status, elapsedMs: elapsed },
					});
				},
			);

			if (!finished.url) {
				throw new Error(`video task ${task.id} finished without a video url: ${JSON.stringify(finished.raw).slice(0, 300)}`);
			}

			const download = await fetch(finished.url, { signal });
			if (!download.ok) throw new Error(`failed to download video: HTTP ${download.status}`);
			const bytes = new Uint8Array(await download.arrayBuffer());
			const mimeType = download.headers.get("content-type")?.split(";")[0] ?? "video/mp4";
			const path = await targetPath(ctx, params.outputPath, params.prompt, mimeType, ".mp4");
			await writeFile(path, bytes);

			const elapsedMs = Date.now() - started;
			return {
				content: [
					{
						type: "text",
						text:
							`Saved ${model} video to ${path} (${(bytes.byteLength / 1024 / 1024).toFixed(1)} MB, ` +
							`${(elapsedMs / 1000).toFixed(0)}s, task ${task.id}). Videos are not attached to the conversation.`,
					},
				],
				details: { kind: "video", model, path, bytes: bytes.byteLength, elapsedMs, status: finished.status, sourceUrl: finished.url },
			};
		},
		renderResult(result, _options, theme) {
			const details = result.details;
			if (details?.error) return new Text(theme.fg("error", `✗ ${details.error}`), 0, 0);
			if (!details?.path) {
				const status = details?.status ? `${details.status}` : "submitting";
				const secs = details?.elapsedMs ? ` ${(details.elapsedMs / 1000).toFixed(0)}s` : "";
				return new Text(theme.fg("warning", `● ${details?.model ?? "video"}: ${status}${secs}`), 0, 0);
			}
			const size = details.bytes ? ` ${(details.bytes / 1024 / 1024).toFixed(1)}MB` : "";
			const secs = details.elapsedMs ? ` ${(details.elapsedMs / 1000).toFixed(0)}s` : "";
			return new Text(`${theme.fg("success", "✓")} ${details.path}${theme.fg("dim", `${size}${secs}`)}`, 0, 0);
		},
	});

	const listMediaModels = async (_args: string, ctx: ExtensionCommandContext) => {
		const videoHint = process.env.YY_MEDIA_VIDEO_BASE_URL
			? `direct Ark endpoint ${process.env.YY_MEDIA_VIDEO_BASE_URL}`
			: "relay route — currently rejected upstream, set YY_MEDIA_VIDEO_BASE_URL to use Ark directly";
		const lines = [
			"Image models (generate_image):",
			...Object.entries(IMAGE_MODELS).map(
				([id, meta]) => `  ${id}${id === DEFAULT_IMAGE_MODEL ? " [default]" : ""}  —  ${meta.note}`,
			),
			"Video models (generate_video):",
			...VIDEO_MODELS.map((id) => `  ${id}${id === DEFAULT_VIDEO_MODEL ? " [default]" : ""}`),
			`  ${videoHint}`,
			`Output dir: ${mediaDir(ctx)}`,
		];
		ctx.ui.notify(lines.join("\n"), "info");
	};

	// Primary name plus underscore/singular aliases, so the command is easy to hit.
	pi.registerCommand("media-models", {
		description: "List yy relay image/video generation models",
		handler: listMediaModels,
	});
	for (const alias of ["media_models", "media-model", "media_model"]) {
		pi.registerCommand(alias, { description: "Alias of /media-models", handler: listMediaModels });
	}
}
