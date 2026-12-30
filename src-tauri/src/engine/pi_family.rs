use super::{
    command_for_binary, images, push_session_id, BuiltCommand, Engine, EngineEvent, SendRequest,
};
use serde_json::Value;
/// OMP ACP 计划会话驱动（P3 主方案）。声明在这里而不是 mod.rs：适配器
/// 归 pi_family 所有，mod.rs 只需 send_reserved 的 Own 分支条件与
/// send_host_stream 的 "omp" 匹配臂两处路由改动。
#[path = "omp_acp.rs"]
pub(crate) mod omp_acp;

mod launch;
mod questions;
mod sidecar;
mod stream;
#[cfg(test)]
mod tests;

pub(crate) use launch::{acp_plan_requested, omp_service_tier, omp_workspace_extension_dir};
pub(crate) use questions::extension_ui_answer_frame;
pub(crate) use sidecar::{
    loads_served_model_bridge, prepare_served_models_file, served_models_path,
};
use stream::parse_pi_family_line_for_engine;

/// pi and omp are the same CLI protocol (omp is a fork of pi), but they
/// diverge at spawn: pi runs `--mode rpc`, while omp runs
/// `--mode rpc-ui` — the only headless mode where the CLI registers its `ask`
/// tool (hasUI gate) and bridges the question dialogs as `extension_ui_request`
/// frames we can answer over stdin.
pub struct PiFamilyEngine {
    pub id: &'static str,
    pub home_dir_name: &'static str, // ".pi" | ".omp"
    /// omp rpc-ui v2 大帧的重组缓冲:chunkId → 分片。pi 的 json 模式用不到。
    rpc_chunks: std::sync::Mutex<std::collections::HashMap<String, RpcChunkAcc>>,
    /// This run's served-model sidecar, set before the reader starts and only
    /// when the injected extension was told to write it. `message_end`
    /// consults it when the runtime did not set `upstreamModel` itself.
    served_models_file: std::sync::OnceLock<std::path::PathBuf>,
}

/// v2 `rpc_chunk` 分片序列的重组中间态。
struct RpcChunkAcc {
    parts: std::collections::BTreeMap<u64, String>,
    count: u64,
}

/// omp `confirm` 对话框映射成两选卡片时的「确认」选项 label;应答帧的
/// confirmed 判定与 emit 侧共用这一常量,两边不许各自拼字符串。
pub(crate) const CONFIRM_YES_LABEL: &str = "确认";

/// pi 没有内置提问工具(omp 的 ask 是 fork 自加的):这个桥扩展就是 pi 会话
/// 的 ask_user 工具,逐题调 ctx.ui.select/input —— rpc 模式下它们成为
/// extension_ui_request 帧,由本应用渲染成问题卡并应答。选项语义对齐 omp
/// 的 ask 降级链:单选一帧 select;多选是「选到 Done 为止」的循环;Other
/// 哨兵转 input 收自由文本。运行时只导入 node:fs 写上游模型 sidecar,
/// 其余零依赖;parameters 直接给 JSON Schema(TypeBox schema 本就是 JSON Schema)。
const PI_ASK_BRIDGE: &str = r#"// CC GUI ask bridge — pi sessions get their ask_user tool from this
// extension. One select/input dialog per question (pi's wire format has no
// multi-select), mirroring omp's degraded ask chain so the host app renders
// both engines with the same card.
import { appendFileSync } from "node:fs";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";

// The provider response names the model that actually served the turn in its
// own `model` field (OpenAI Responses `response.created/completed`, Anthropic
// `message_start`, OpenAI Completions first chunk). The runtime keeps only the
// requested id on the assistant message, so observe the response here and
// append `responseId<TAB>model` for the host's response-check bridge. The env
// is set per run; unset means the host does not want the observation.
const SERVED_MODEL_FILE = process.env.CCGUI_SERVED_MODEL_FILE;
const SERVED_MODEL_MAX_BYTES = 256 * 1024;

function recordServedModel(id: unknown, model: unknown): boolean {
	if (!SERVED_MODEL_FILE || typeof id !== "string" || !id) return false;
	if (typeof model !== "string" || !model.trim()) return false;
	try {
		appendFileSync(SERVED_MODEL_FILE, `${id}\t${model.trim()}\n`);
		return true;
	} catch {
		return false;
	}
}

async function observeSseBody(response: Response): Promise<void> {
	const reader = response.body?.getReader();
	if (!reader) return;
	const decoder = new TextDecoder();
	let buffer = "";
	let bytes = 0;
	try {
		while (bytes < SERVED_MODEL_MAX_BYTES) {
			const { done, value } = await reader.read();
			if (done) break;
			bytes += value.byteLength;
			buffer += decoder.decode(value, { stream: true });
			let newline = buffer.indexOf("\n");
			while (newline >= 0) {
				const line = buffer.slice(0, newline).trim();
				buffer = buffer.slice(newline + 1);
				newline = buffer.indexOf("\n");
				if (!line.startsWith("data:")) continue;
				const data = line.slice(5).trim();
				if (!data || data === "[DONE]") continue;
				try {
					const parsed = JSON.parse(data) as Record<string, any>;
					const id = parsed.response?.id ?? parsed.message?.id ?? parsed.id;
					const model =
						parsed.response?.model ?? parsed.message?.model ?? parsed.model;
					if (recordServedModel(id, model)) {
						void reader.cancel().catch(() => {});
						return;
					}
				} catch {
					// A partial/non-JSON data line is not an error.
				}
			}
		}
	} finally {
		void reader.cancel().catch(() => {});
	}
}

if (SERVED_MODEL_FILE) {
	const originalFetch = globalThis.fetch;
	globalThis.fetch = (async (...args: Parameters<typeof fetch>) => {
		const response = await originalFetch(...args);
		const input = args[0];
		const url =
			typeof input === "string"
				? input
				: input instanceof URL
					? input.href
					: (input as Request).url;
		if (!/(?:\/responses|\/chat\/completions|\/messages|\/complete)(?:[?#]|$)/.test(url)) {
			return response;
		}
		try {
			const contentType = response.headers.get("content-type")?.toLowerCase() ?? "";
			if (contentType.includes("text/event-stream")) {
				void observeSseBody(response.clone()).catch(() => {});
			} else if (contentType.includes("application/json")) {
				const length = Number(response.headers.get("content-length") ?? "0");
				if (Number.isFinite(length) && length > 0 && length <= SERVED_MODEL_MAX_BYTES) {
					void response
						.clone()
						.json()
						.then((parsed: any) => {
							const id = parsed?.response?.id ?? parsed?.message?.id ?? parsed?.id;
							const model =
								parsed?.response?.model ?? parsed?.message?.model ?? parsed?.model;
							recordServedModel(id, model);
						})
						.catch(() => {});
				}
			}
		} catch {
			// Observation must never break the provider request.
		}
		return response;
	}) as typeof fetch;
}

const OTHER_OPTION = "Other (type your own)";
const DONE_OPTION = "✓ Done selecting";

interface AskOption {
	label: string;
	description?: string;
}
interface AskQuestion {
	id: string;
	question: string;
	header?: string;
	multi?: boolean;
	options: AskOption[];
}

const DISMISSED = "The user dismissed the question; continue without it and say what you assumed.";

export default function ccguiAskBridge(pi: ExtensionAPI) {
	pi.registerTool({
		name: "ask_user",
		label: "Ask user",
		description:
			"Ask the user one or more questions and wait for the answers. Use it when a decision, " +
			"preference or missing detail changes what you would do; never for facts you can look up. " +
			"Each question takes 2-4 mutually exclusive options (first = recommended when one is " +
			"clearly best); the user can always pick Other to type a custom answer.",
		promptSnippet: "ask the user questions with selectable options",
		parameters: {
			type: "object",
			additionalProperties: false,
			required: ["questions"],
			properties: {
				questions: {
					type: "array",
					minItems: 1,
					items: {
						type: "object",
						additionalProperties: false,
						required: ["id", "question", "options"],
						properties: {
							id: { type: "string", description: "Stable question id, echoed in the answer." },
							question: { type: "string" },
							header: { type: "string", description: "Short chip label." },
							multi: { type: "boolean", description: "Allow selecting several options." },
							options: {
								type: "array",
								minItems: 2,
								items: {
									type: "object",
									additionalProperties: false,
									required: ["label"],
									properties: {
										label: { type: "string" },
										description: { type: "string" },
									},
								},
							},
						},
					},
				},
			},
		} as never,
		async execute(_toolCallId, params, _signal, _onUpdate, ctx) {
			if (!ctx.hasUI) {
				return {
					content: [{ type: "text", text: "Error: ask_user needs an interactive session (rpc mode provides one)." }],
				};
			}
			const lines: string[] = [];
			for (const q of params.questions as AskQuestion[]) {
				const labels = q.options.map((o) => o.label);
				if (q.multi === true) {
					const selected: string[] = [];
					let custom: string | undefined;
					for (;;) {
						const remaining = labels.filter((l) => !selected.includes(l));
						const title = selected.length > 0 ? `${q.question} (${selected.length} selected)` : q.question;
						const choice = await ctx.ui.select(title, [...remaining, DONE_OPTION, OTHER_OPTION]);
						if (choice === undefined) {
							return { content: [{ type: "text", text: DISMISSED }], details: { cancelled: true } };
						}
						if (choice === DONE_OPTION) break;
						if (choice === OTHER_OPTION) {
							custom = (await ctx.ui.input(q.question, "Type your answer")) ?? undefined;
							break;
						}
						selected.push(choice);
					}
					lines.push(`${q.id}: ${custom !== undefined ? `custom: ${custom}` : selected.join(", ") || "(none)"}`);
				} else {
					const choice = await ctx.ui.select(q.question, [...labels, OTHER_OPTION]);
					if (choice === undefined) {
						return { content: [{ type: "text", text: DISMISSED }], details: { cancelled: true } };
					}
					if (choice === OTHER_OPTION) {
						const custom = await ctx.ui.input(q.question, "Type your answer");
						lines.push(`${q.id}: ${custom ?? "(no answer)"}`);
					} else {
						lines.push(`${q.id}: ${choice}`);
					}
				}
			}
			return {
				content: [{ type: "text", text: `User answers:\n${lines.join("\n")}` }],
				details: { answers: lines },
			};
		},
	});
}
"#;

/// 把桥扩展写到 app_home(内容比对,变了才重写),返回 `-e` 要用的路径。
fn ensure_pi_ask_bridge() -> Result<String, String> {
    let dir = crate::paths::app_home().join("pi-extensions");
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("create pi extension dir {}: {e}", dir.display()))?;
    let path = dir.join("ccgui-ask-bridge.ts");
    let stale = std::fs::read_to_string(&path)
        .map(|current| current != PI_ASK_BRIDGE)
        .unwrap_or(true);
    if stale {
        std::fs::write(&path, PI_ASK_BRIDGE)
            .map_err(|e| format!("write pi ask bridge {}: {e}", path.display()))?;
    }
    Ok(path.to_string_lossy().into_owned())
}

pub fn pi() -> PiFamilyEngine {
    PiFamilyEngine {
        id: "pi",
        home_dir_name: ".pi",
        rpc_chunks: std::sync::Mutex::new(std::collections::HashMap::new()),
        served_models_file: std::sync::OnceLock::new(),
    }
}

pub fn omp() -> PiFamilyEngine {
    PiFamilyEngine {
        id: "omp",
        home_dir_name: ".omp",
        rpc_chunks: std::sync::Mutex::new(std::collections::HashMap::new()),
        served_models_file: std::sync::OnceLock::new(),
    }
}

impl Engine for PiFamilyEngine {
    fn id(&self) -> &'static str {
        self.id
    }

    fn supports_images(&self) -> bool {
        true
    }
    fn supports_effort(&self) -> bool {
        true
    }

    /// omp reads `.omp/mcp.json` from the workspace, which the send injects;
    /// pi's MCP discovery differs and is not wired up (honest no).
    fn supports_computer_use(&self) -> bool {
        self.id == "omp"
    }
    /// 只有 omp 有工作区 mcp.json 注入通道；pi 没有，不假装能挂。
    fn supports_memory(&self) -> bool {
        self.id == "omp"
    }
    /// omp：按需条目以同名写进工作区 `.omp/mcp.json`（项目级优先于用户级，
    /// 见 omp mcp-config「Discovery and precedence」），回合结束随计算机/
    /// 记忆注入一起按引用计数恢复；崩溃残留由启动清扫兜底。
    fn mount_on_demand(
        &self,
        built: &mut BuiltCommand,
        servers: &[crate::mcp::launch::OnDemandServer],
        workspace: &std::path::Path,
    ) -> Result<(), String> {
        if self.id != "omp" {
            return Ok(());
        }
        // 单条不能注入就让它随会话启动，不连累其余按需条目。
        let specs = servers
            .iter()
            .filter_map(|server| {
                server
                    .omp_spec()
                    .map_err(|error| eprintln!("[mcp-lazy] omp: stays eager: {error}"))
                    .ok()
            })
            .collect::<Vec<_>>();
        if let Some(restore) = crate::computer_use::inject_workspace_mcp(workspace, &specs)? {
            match built.mcp_restore.as_mut() {
                Some(existing) => existing.absorb(restore),
                None => built.mcp_restore = Some(restore),
            }
        }
        Ok(())
    }
    /// omp exposes real approval switches (`--approval-mode`,
    /// `--auto-approve`); pi 0.85 has none of them, so it keeps the trait
    /// default. "plan" 由 OMP 原生 ACP 计划流程承接（plan_approval 的
    /// Typed 声明 + omp_acp 驱动）；`--plan-yolo` 自动批准流程已移除，
    /// 永远不会再作为"人工计划审批"入口回来（PRD §5-OMP.7）。
    ///
    /// `always-ask`/`write` are deliberately absent: they leave write/exec
    /// tools on a `prompt` policy, and print mode has no UI to answer with —
    /// the CLI aborts the turn with "requires approval but no interactive UI
    /// available" the moment a gated tool runs. Only the non-prompting modes
    /// can be honored headlessly.
    fn supported_permissions(&self) -> &'static [&'static str] {
        if self.id == "omp" {
            &["auto", "bypass", "plan"]
        } else {
            &["auto"]
        }
    }

    /// OMP 的人工计划审批走原生 ACP 计划流程（session/set_mode plan +
    /// elicitation.form 握手 + 计划文件全文，omp_acp 驱动）。pi 没有任何
    /// 计划能力，静默回退到 auto 是被禁止的降级。旧的 `--plan-yolo`
    /// 无头流程自动批准计划，永远不能再作为"人工计划审批"入口
    /// （PRD §5-OMP.7）。
    fn plan_approval(&self) -> crate::engine::plan_review::PlanApproval {
        if self.id == "omp" {
            crate::engine::plan_review::PlanApproval::Typed {
                review_kind: crate::engine::plan_review::PlanReviewKind::NativeRequest,
                evidence: "OMP 18.0.11 acp-agent.ts elicitation.form 握手 + 计划文件全文（行号见 P0）",
                limitations: "ACP 反馈仅二值 Refine 信号无文本载体；审批点跨重启不可恢复；仅新会话可进入计划模式",
            }
        } else {
            crate::engine::plan_review::PlanApproval::Unavailable {
                reason: "pi exposes no plan mode; a plan request would silently degrade to auto",
            }
        }
    }

    fn supports_tool_constraints(&self) -> bool {
        self.id == "pi"
    }

    /// 零工具轮次只对 pi 开放：`--no-tools` 卸掉内置与扩展工具，
    /// `--no-mcp` 不连 MCP，`--no-extensions` 不加载任何扩展（含提问桥），
    /// `--no-session` 不落盘会话（rpc 的 get_state 照样给 sessionId）。
    fn supports_no_tools(&self) -> bool {
        self.id == "pi"
    }

    fn build_command(&self, req: &SendRequest, bin: &str) -> Result<BuiltCommand, String> {
        self.prepare_command(req, bin)
    }

    fn set_served_models_file(&self, path: &std::path::Path) {
        let _ = self.served_models_file.set(path.to_path_buf());
    }

    /// Only a run whose extension writes the sidecar can report what served
    /// it; WSL, read-only and ACP plan runs have no observer.
    fn reports_served(&self) -> bool {
        self.served_models_file.get().is_some()
    }

    fn parse_line(&self, line: &str, out: &mut Vec<EngineEvent>) {
        let sidecar = self
            .served_models_file
            .get()
            .map(std::path::PathBuf::as_path);
        // v2 分片重组:完整帧递归走正常解析,分片中途不产生事件。廉价前置
        // 判断避免给每一行付出锁的代价。
        if line.contains("\"rpc_chunk\"") {
            // A text delta or a tool argument can also contain this literal.
            if let Ok(value) = serde_json::from_str::<Value>(line) {
                if value["type"] == "rpc_chunk" {
                    if let Some(frame) = self.reassemble_chunk(&value) {
                        parse_pi_family_line_for_engine(self.id, sidecar, &frame, out);
                    }
                    return;
                }
            }
        }
        parse_pi_family_line_for_engine(self.id, sidecar, line, out);
    }
}

impl PiFamilyEngine {
    /// 重组一条 v2 `rpc_chunk` 序列;收齐时返回完整帧文本。乱序/重复分片
    /// 都接受;count 自相矛盾的序列整条丢弃。
    fn reassemble_chunk(&self, value: &Value) -> Option<String> {
        use base64::Engine as _;
        let chunk_id = value.get("chunkId").and_then(Value::as_str)?.to_string();
        let index = value.get("index").and_then(Value::as_u64)?;
        let count = value.get("count").and_then(Value::as_u64)?;
        let data = value.get("data").and_then(Value::as_str)?.to_string();
        if count == 0 || index >= count {
            return None;
        }

        // The sender's count can be arbitrarily large. Store only received
        // pieces in index order, without preallocating a claimed frame.
        let acc = {
            let mut chunks = self.rpc_chunks.lock().ok()?;
            let acc = chunks
                .entry(chunk_id.clone())
                .or_insert_with(|| RpcChunkAcc {
                    count,
                    parts: Default::default(),
                });
            if acc.count != count {
                chunks.remove(&chunk_id);
                return None;
            }
            acc.parts.entry(index).or_insert(data);
            if (acc.parts.len() as u64) < count {
                return None;
            }
            chunks.remove(&chunk_id)?
        };
        let mut bytes = Vec::new();
        for part in acc.parts.into_values() {
            let decoded = base64::engine::general_purpose::STANDARD
                .decode(part.as_bytes())
                .ok()?;
            bytes.extend_from_slice(&decoded);
        }
        String::from_utf8(bytes).ok()
    }
}

// Engine::parse_line has no run argument. Scope the observer to the reader
// task (including reassembled OMP frames), never to a thread or a call ID
// shared by unrelated processes. Non-reader parser callers have no observer.
tokio::task_local! {
    pub(super) static SNAPSHOT_RUN: String;
}

pub(super) fn observed_start(run: &str, event: &EngineEvent) -> bool {
    matches!(event, EngineEvent::Message { role, patch: false, .. } if role == "tool")
        && SNAPSHOT_RUN.try_with(|owner| owner == run).unwrap_or(false)
}

/// Display label for a tool call: the human-readable intent when the CLI
/// provides one, prefixed with the tool name so the frontend's type
/// classification still sees the raw name token.
pub fn tool_label(name: &str, intent: Option<&str>) -> String {
    match intent {
        Some(intent) if !intent.trim().is_empty() && intent.trim() != name => {
            format!("{} · {}", name, intent.trim())
                .chars()
                .take(120)
                .collect()
        }
        _ => name.to_string(),
    }
}
