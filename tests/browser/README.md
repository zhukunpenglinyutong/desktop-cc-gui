# Chat streaming regression

## Long conversation replay

Run `pnpm bench:chat` at the repository root and open the printed loopback URL.
Keep the tab in front, use the same viewport and motion settings for each sample,
and reload to repeat. Stop the preview with Ctrl+C. This builds just
`chat-stress.html` in a separate cache directory using the production Vite
settings. The page also works on the dev server, where React development
checks and HMR can change the results.

Ten sessions start with 100,000 messages each. Their independent arrays
share the settled history objects. One real `MessageTimeline` mounts in a
960 × 640 container. After ten warm-up frames, each stream receives 150
packets on a 20 ms schedule, ten numbered text units per packet. This models
500 units/s/session for three seconds. There is no tokenizer, engine, native
IPC, disk load or second visible timeline. A late timer sends overdue packets
without moving the remaining deadlines. The real store decides when to flush.

Append `?formatted` to the replay URL for a Markdown control. Each reply starts
with a bold session label. The displayed text is identical to the default run.
The replay checks the original Markdown in the store, the rendered text and
the final `strong` element. Compare the two modes separately.

Use `?rich` for a different workload. Five successive packets build a paragraph
with CJK, combining marks and emoji, a GFM table, a fenced TypeScript example
and a unique bold checkpoint. The replay sends 30 blocks per session on the
same 20 ms packet schedule. It checks each raw message and the foreground
paragraphs, table cells, code text and bold labels after settlement.
While a table or fence is still open, Markdown may reshape earlier text.
The live check tracks the last completed checkpoint and waits for the next
one in order. In this mode only, `scheduledToDomP95Ms` measures 30 samples
from the scheduled **closing packet** of each block to the first frame where
its entire label appears in a `strong` element. This input has variable packet
sizes. Compare it with other rich runs only.

The JSON readout reports milliseconds at the 95th percentile.

| Field | Interval |
|---|---|
| `storeToLayoutP95Ms` | Foreground store notification to the parent React layout effect, per commit. Excludes earlier buffering and later Markdown reveal. |
| `scheduledToLayoutP95Ms` | Packet deadline to the commit containing its text in the store. Coalesced packets keep their original deadlines. |
| `scheduledToDomP95Ms` | Packet deadline to the first sampled animation frame with the full prefix in the foreground DOM, including delayed reveal and settlement. This does not measure screen paint. |
| `frameGapP95Ms` | Time between animation frame callbacks during streaming, excluding mount and settlement. |

`PASS` requires the expected final text and completed runs in all ten stores,
all packet endpoints observed, correctly ordered prefixes in sampled mounted
rows, exact final DOM text and at most 1 px remaining to scroll. For a separate
interaction check, wheel up far enough to unmount the reply during the run,
pause, then wheel back to the bottom before the stream ends. The reading
position should hold during the pause and follow the growing reply on return.
Exclude that run from timing comparisons. The separate
`pnpm bench:chat-stream` command times event routing, manual flushes and tool
updates without mounting React or pacing the input in real time.

### Closed tabs and idle timelines

Append `?resources` to the replay URL in a fresh, foreground browser tab.
This runs with synthetic sessions, page-local storage stubs and no native
commands. Four real timelines share the same viewport. Three have six
generated bot badges each. The fourth has only text. The fixture switches
to the fourth, waits for layout to settle, counts avatar canvas clears for
about two seconds, then returns to the first. `PASS` requires all 18 canvases
to stay mounted with zero idle draws. Motion must run before and after the
switch unless reduced motion is enabled.

After unmounting, the fixture closes ten running tabs and delivers their
`done` events in one batch. Each tab has two independent 1.1 million byte
ASCII tool results, one in each history array. All ten must survive close.
After settlement only the newest three full histories should remain, with
no open tabs, routed runs or streaming flags.

For manual profiling use `?resources&step`. Click Next to leave each phase.
Use a fresh browser context for each run and keep the page visible throughout.

1. At `idle` count document `visibilitychange` listeners and measure the
   difference in CDP `Performance.getMetrics` ThreadTime over two seconds
   with `Performance.enable({timeDomain: "threadTicks"})`. This is renderer
   main-thread CPU time. The draw counter also covers profiler setup until
   Next, so use `idleMs` for its exact duration.
2. At `empty` collect garbage with `HeapProfiler.collectGarbage`, then
   record `Runtime.getHeapUsage`. Click Next and repeat at `done`. Compare
   `backingStorageSize` and `usedSize` separately. Chromium can keep the
   decoded strings outside the JS heap. Neither value measures process RSS.
   Timings are diagnostic only. See the [recorded comparison](../../docs/invariants.zh-CN.md#关闭会话与空闲时间线).

### Native WebView replay

Run `pnpm bench:chat:native` with the project's Rust and Tauri build tools
installed. It builds the replay once in a temporary directory and runs
`plain`, `formatted`, then `rich`. To choose the sequence or repeat a case,
run e.g. `pnpm bench:chat:native rich plain rich`. Leave each 1024 × 760
window visible, without scrolling. A fresh window closes and prints a JSON
record after each run. The first failure stops the sequence. A missing
report, early close or 30 s timeout fails the command.

The Rust example uses the platform WebView in a private Tauri test window.
Only the Vite fixture and its assets are served. It does not start a web
server, initialize the desktop app, read the session database, register
application IPC commands or run a model. Input still enters the frontend
event handler directly. The two title changes report synthetic test data.

| Additional field | Scope |
|---|---|
| `hostCpuMs`, `hostCpuPct`, `hostWallMs` | Host process CPU time, percentage of one core and elapsed wall time between start and result notifications. Includes settlement, excludes window launch and warm-up. CPU fields are null where the Unix process clock is unavailable. Other processes, including WebKit content and GPU services, are excluded. |
| `liveRenderCommits`, `liveRenderTotalMs`, `liveRenderMaxMs` | Count, total and longest render-to-layout durations from the live Markdown recorder. Wall time includes React work. These numbers cannot be interpreted as CPU time or time to paint. |
| `resizeSamples`, `maxResizeGap` | Count of virtual content resize observations and maximum remaining scroll distance in CSS pixels after the follow handler runs. No screen capture. |
| `hidden`, `reducedMotion` | Whether the document was hidden during sampling, and the system motion preference. Compare like settings. |

Native timeline runs additionally require a visible document, recorded live commits,
multiple size observations and no more than 1 px left to scroll after any
observed resize. Performance values are measurements, not CI thresholds.

### Long Markdown replay

Run `pnpm bench:chat:native rich50 rich100 code50 code100` or append one
mode such as `?code100` to the browser replay URL. These optional cases
mount one real `Markdown` component in a 960 × 640 container after ten
warm-up frames. They bypass the timeline, store, engine and IPC. The
suffix gives the starting length in thousands of UTF-16 units. Each
`rich` case here contains 125 or 250 paragraphs with GFM tables and
TypeScript fences. Each `code` case contains one closed TypeScript fence.

The first phase mounts a historical reply. `historyFirstMs` ends at the
first frame with content, including the initial plain snapshot.
`historyReadyMs` ends when all placeholders are gone and every code block
has its highlighted final comment. The second phase appends a paragraph
to the same reply in 60 packets at 20 ms intervals, settling on packet 60.
`scheduledToDomP95Ms` includes missed deadlines and settlement, ending at
the first sampled frame with each complete prefix. `liveRenderTotalMs`
only sums live commits, excluding settlement. `historyMaxFrameMs` and
`liveMaxFrameMs` are the longest frame callback gaps in each phase,
including one extra frame at the end. None of these measures screen paint.

Passing requires a visible document throughout measurement, live commits,
exact paragraphs, table cells and code before and after appending, and
complete, ordered packet boundaries in sampled frames. Every live sample
also checks the code block count and the first and last code elements'
identity and final highlight. None of the single-reply cases scroll the
virtual list.

Run `pnpm bench:chat:native grow50 grow100` or use `?grow50` or `?grow100`
to append **inside** an open TypeScript fence. `openReadyMs` measures
the initial streaming mount until the complete 50,000 or 100,000 unit
source renders as code. All 60 comment lines arrive at 20 ms intervals
while the fence stays open. Each frame checks the original code and
complete packet boundaries, including Chinese, emoji and combining marks.
Here `scheduledToDomP95Ms`, `liveRenderTotalMs` and `liveMaxFrameMs` cover
just this append phase. After packet 60 appears, a separate update closes
the fence and ends streaming. `settleReadyMs` measures that update until
the final comment is highlighted and all busy markers are gone.
`settleMaxFrameMs` includes one extra frame after completion. The full
code must remain unchanged on every sampled frame during settlement.

Open `/tests/browser/sidebar-loaded-sessions.html` for the session list's
left-rail collapse control. Load another page of synthetic conversations,
collapse them from the gutter button, confirm the workspace stays expanded
and the list returns to its initial page, then load more again. The fixture
checks `elementFromPoint` as soon as new rows appear, covering the left edge of both pagination controls and
the rail itself, and confirms the arrow stays at the visible top while the
outer sidebar scrolls. Both modes check that a long session title truncates
within its row. Open `?grouped=true` to also check a named workspace group
and the engine-group chevron. Hover the workspace header and click ＋ or ×.
The readout should show `new synthetic` or `remove synthetic` respectively.
No saved conversation or engine process is used.

Open `/tests/browser/file-tree-features.html?reset=1` for the real file tree
against a synthetic directory listing. Expand `a` once to reach
`a/b/c` and show its file. The readout shows every
`listDir` call: Expand Loaded must not add calls, Collapse All leaves the
workspace root open. The Git ignore toggle hides only entries marked ignored;
dotfiles and tracked `build` remain visible. Switch between workspaces A and B, then reload
without `?reset=1` to verify independent expanded paths. The
fixture does not read the real disk or test native directory permissions.

Open `/tests/browser/workspace-pin.html` to try the real workspace sidebar with
synthetic projects. Right-click a project to pin or unpin it; pinned projects
stay in their own group and show a small pin icon. Drag the folder handle to
reorder within pinned or regular projects. The fixture uses in-memory IPC and
does not change registered workspaces; refresh restores its initial state.

Open `/tests/browser/interface-typography.html` for the real General settings
controls with in-memory persistence. Expand Advanced and change the UI,
content and code sizes independently using px inputs (blur or Enter to save).
UI text preserves its hierarchy and weight options; chat prose and code have
separate size controls. Code fonts and sizes apply to inline/fenced code, real
CodeMirror, diffs and a real xterm terminal; icons and padding stay fixed.
Select Custom font family to enter a local CSS family list (placeholder only);
Custom remains a separate desktop file-upload category. Reset restores only the
four typography fields, not fonts. Persistence is fixture-only, not the running app.

Open `/tests/browser/concurrent-status.html` for concurrent session indicators:
the real `AiChatSidebar` and `SessionTab` each render 1, 6 (default), or 12
synthetic sessions, plus the workspace header's aggregate run dot (one per
workspace, present only while something streams). Switch Processing / Retry /
Complete, light / dark, and Normal / Reduced motion. The fixture selects the
shipped reduced-motion CSS declaration by changing its media condition, without
overriding its animation styles. Processing must retain a changing `transform`
on all status dots, while
Retry, Complete and Reduced motion must have no running status animation.
The JSON readout reports FAIL if an active keyframe includes any property other
than `transform` or `opacity` (including `boxShadow`, `filter` or
`backgroundPosition`). This checks animation contracts and visible states,
not native CPU/GPU usage; no model, real IPC or saved conversation is used.

Open `/tests/browser/relay-plugin.html` for the installable Relay plugin's actual
React UI with a fake Agent transport. The plugin source is a sibling checkout at
`../ccgui-plugin/ccgui-plugin-plan-execute-relay` (dev server allows sibling
plugin repos per `vite.config.ts`); without that checkout the page cannot load.
Configure the two nodes, send two planning turns, verify that neither reply
starts execution, then approve the latest plan.
An unsent draft must disable approval. The visible request counter distinguishes
planning and execution. Test editing/version selection, stopping, and returning
to regular chat. No real model, credentials, CLI or workspace files are used.
This is not evidence of native read-only enforcement or live-model correctness.

Open `/tests/browser/process-disclosure-bounded.html` for large process groups.
The production disclosure renders 120 or 500 synthetic tools with at most 40
items per page. Previous/next/latest preserve access to every item; append while
reading an earlier page must not switch it. Arguments and results remain lazy.
This is a DOM-bound check, not a native CPU benchmark.

Open `/tests/browser/bot-editor.html` for the real 智能体 pane and bot editor
against in-memory bots: the list shows identity, runtime and skill counts,
filters and pin toggles work, a row opens the full-bleed editor, the avatar
studio repaints the generated avatar (canvas, not SVG — the 36px list rows
paint new frames too, sample one canvas twice to check it is animating, not
frozen), and 拼装预览 lists the blocks the model
would receive (empty ones marked 已省略, blocks waiting on a tool this build
lacks marked 即将支持). The
`?open=1&tab=能力&preview=1&theme=dark` query opens the editor, a section tab,
the preview drawer and the dark theme directly. A short window is the check
for the identity column: it scrolls on its own (the identity card, hints and
footer keep their own heights instead of being squeezed) while the section
column scrolls separately, and none of the dialog's own scrollers paints a
scrollbar (`scrollbar-none`, same as the settings column and the tab strip).
Every `bot_*` invoke is answered from the fixtures: no file is written and no
model is called.

Open `/tests/browser/performance-diagnostics.html` for the real diagnostic dialog
with synthetic native data and the real renderer monitor. The selectable JSON
summary must be bounded to 12,000 UTF-8 bytes; full export keeps all samples in a
separate JSON file. Check the five-minute/60-sample explanation and default-on
toggle: disabling clears the preview, enabling starts a new recording window.
Clipboard refusal retains the summary for manual copy; save cancellation must
not show success. This fixture mocks preference persistence and native samples,
so it does not verify production CPU, restart persistence or cross-window IPC.

With the Vite development server running, open
`http://localhost:1420/tests/browser/stream-throttle.html`.
The page reports `PASS` after exercising actual React StrictMode commits:
completion, replacement, truncation, pending-timer cleanup, continuous Unicode
appends, coalescing and unmount. It needs no model, account or saved conversation.
The visible update count depends on browser scheduling; it is not a model-speed
or frame-rate benchmark.

Open `/tests/browser/run-status-strip.html` with the Vite dev server running to
check the actual chat status strip against seeded chat/git stores. The fixture
shows one settled and one active delegated task; `后台任务完成` appends a hidden
transcript status row, so the pill must move from 1/2 to 2/2 and the detail row
must read 已完成 while streaming remains active. The page waits for the rendered
counts, then switches to `紧凑浮层` (seven files, +233 −79, four completed agents).
It checks that the panel floats above the unchanged composer, opening
`package.json` shows its edit, Esc returns focus to the row then the tab, and
a press outside dismisses the reopened panel. Look for `PASS` or the failed
check in `FAIL`. Use the scenario buttons to replay manually and `切换明暗`
to check both themes. No model, IPC or saved conversation.

Run the deterministic timing, grapheme, Markdown and store regressions with:

```sh
node --experimental-strip-types --test tests/*.test.ts
```

Markdown parsing has a separate budget from the presentation cursor.
The base interval is 32 ms up to 4,000 UTF-16 units, 64 ms up to 16,000
and 128 ms above that. With no Markdown extensions and a last measurable
live commit of 3 ms or less, short replies skip this wait and replies over
16,000 units keep a 64 ms interval. A zero clock reading preserves the
last positive sample for this stream. Slow commits extend the interval
up to 160 ms. Completion bypasses the budget. These limits cannot guarantee
a frame-time bound for very large documents.

Open `/tests/browser/thinking-reveal.html` to check the live thinking panel at
provider speed: the real `ThinkingSurface` replays a 200 tok/s stream (100
characters every 144ms) and samples the rendered body once per animation
frame. The burst must be spread across frames — `largestSingleFrameStep` stays
small and `framesJumpingAtLeast 30 chars` must be 0 after the first paint —
and the page reports `PASS`. Before this fixture's behavior was fixed the
panel rendered each burst in one commit, which read as flashing text. No
model, no IPC, no saved conversation.

Open `/tests/browser/effort-layout.html` to verify the actual model menu keeps
its trigger width and popover position while cycling all five reasoning levels.
The fixture waits for fonts and the entrance animation before measuring; it
uses local React state and never changes app settings or sends a model request.

Open `/tests/browser/usage-pane.html` to check the usage page against a seeded
ledger: the same model recorded once as a relay-qualified slug
("agentrouter qunyou/deepseek-v4-flash") and once as the engine's plain id must
fold into a single row — in 详细数据 and in the chart's hover breakdown — with
the totals summed. A cache-bearing turn is seeded too, so the summary row must
read 累计 = 输入 + 输出 (输入 being the whole prompt side: fresh + cache). It
also replays a live report (`usage://changed`) to show the page growing
mid-turn. No app, no database, no saved state.
Open `/tests/browser/palette-ime.html` in WebKit and Chromium with the Vite
dev server running. The title changes to `PASS` when IME Escape leaves the
command palette and Settings open and the next plain Escape closes only
the palette. The fixture uses a native dialog, synthetic composition events
and a local IPC stub. For a desktop check, open the palette above Settings,
type `shezhi` with Pinyin and cancel the candidates before closing the palette.

Open `/tests/browser/plan-review.html` for the plan preview & approval UI:
timeline cards in every lifecycle state (draft / awaiting / superseded /
approved / expired) with accessible status text, the approval dock over the
composer (three actions, exec-permission readout, no approve focus by
default), and a long Markdown plan (Chinese, emoji, GFM table, code fences,
超长文) both inline and in the full-preview side panel (Esc/backdrop close
sends nothing). The store is seeded statically; no model, no backend, no
saved conversation.

Open `/tests/browser/split-layout.html` to check the conversation split view
(Trellis-style tiling) against real layout: the real `SplitLayout`,
`SplitDragProvider` and `ChatConversation` render one column first; dragging a
sidebar session onto the right edge must create a second pane at the half-width
divider (with its header and one divider, layout persisted in localStorage),
「向下分屏」 must add an empty pane with the drag/new-chat hint, closing it must
return to two panes, dragging a pane header onto another pane's center must swap
their sessions, dragging a session tab from the real tab strip down into the
conversation area must split there too (a horizontal drag inside the strip still
reorders), dragging the divider must follow the pointer ratio and clamp at
the 220px minimum pane, and closing down to one pane must return to the solo
column and clear the stored layout. The chat store's `focusTab` and the git
store's IPC actions are stubbed; no app, no backend, no model.

Open `/tests/browser/collapsible-message.html` to check the long-message
collapse: a user message taller than 480px clamps to 320px behind a bottom
fade into the bubble fill with a centered chevron, the chevron toggles
expand/collapse, and a short message is never clamped. No model or session.

Open `/tests/browser/changelog-dialog.html` to check the version-history
dialog layout (Settings → About → 版本记录): the release-notes body must
scroll (ModalShell's inner Dialog passes the flex height through), the footer
pager stays inside the modal, the header carries the Star button instead of
the old banner strip, and paging reaches the oldest entry. No app or backend.

Open `/tests/browser/file-search-overlay.html` to check the file panel's
workspace search (tree right-click → 搜索文件) inside the panel's own 280px
column: the scope buttons stand in for the right-clicked folder, and the store
readout below the panel shows what the overlay asked the store to do. Typing
`store` under scope **src** must list `src/features/files/store.ts`; typing
`sibling` under scope **src** must show 无匹配文件 while the same query under
**工作区根** finds `src-extra/sibling.ts` — a folder scope may not sweep in a
sibling whose name shares its prefix. Arrow keys move the highlighted row,
Enter opens the file (the readout then shows it under `openFiles` and
`read_file` in `invoked`), Escape closes the overlay. The index and the file
read come from a stubbed `list_file_index` / `read_file`; no app, no database.

Open `/tests/browser/retry-progress.html` to check the tail indicator's
provider-retry chip. The buttons cycle no-retry, claude `api_retry 3/10`,
codex `Reconnecting 1/5` and an omp retry with no reported ceiling: the chip
must read `重试中 x/y` (or `重试中 x` when the CLI reports no max) in the
warning tone at the end of the meta row, carry the provider's own reason as
its tooltip, and be absent entirely when nothing is being retried. No model,
no IPC, no saved conversation.

Open `/tests/browser/response-check.html` to check the tail indicator's
response check. Synthetic `launch`/`served` engine events run through the real
store: 一致 must show the default-colored circled check, 模型不一致 (both
sides differ) and 档位降级 (same model, downgraded level) the amber circled
caution, 版本差异 a dated snapshot of the requested family (a match, not a
substitution), and 未上报 no badge at all — an unreported side is unknown,
never a pass. 已结算 drives a `done` event through the store and renders the
real settled row (`MessageRow`): the recorded check must survive the turn's
end and stay reachable (hover the row, then the badge). Hovering the badge
must open the card (请求模型 / 响应模型 / 请求档位 / 响应档位, with 不一致 on
a differing response value, 未上报 on a missing one). No model, no IPC, no
saved conversation.

Open `/tests/browser/touch-scroll-follow.html` in a **touch-emulated** viewport
(390x844) to check the timeline's tail-follow intent on a phone, where the
web-remote UI runs. Swipe up into history and the fixture's refs must read
`following: false`; growing the list (the `grow` button stands in for streaming
and tool rows) must then leave the viewport where the reader left it, not pull
it back to the tail. Swiping back down to the bottom resumes following, and the
next growth pins to the tail again. Both hooks under test (`useScrollFollow`,
`useTailPin`) are the production ones; the rows are static, so no model, no IPC
and no saved conversation. Note the refs are not reactive — read them through
the `window.__live()` probe, not the rendered readout.

Open `/tests/browser/workspace-drag.html` to check the sidebar workspace
drag with synthetic pointer gestures against the real AiChatSidebar:
dropping a row onto another group's container reports
`onDropWorkspaceToSection` with the group id, dropping onto 已归档 reports
the archived sentinel, dropping onto the ungrouped block reports null, a
single-member section still has a working grip, empty groups stay visible
and accept drops, and a plain in-section drag still commits
`onReorderWorkspaces` without also firing a section drop. Dropping on blank
panel padding and cancelling must discard the preview. Dragging to the
fixed Archived entry with a zero count must archive once without reordering.

Open `/tests/browser/sidebar-narrow-english.html` to check the workspace heading,
Collapse, Restore, Filter, Add, Archived and Back controls at 200px. Use `?lang=zh` or `?lang=ko` for
localized labels and `?many` for a three-digit archive count.
`/tests/browser/workspace-tab-roundtrip.html` checks that visiting the archive
preserves loaded sessions and scroll position, including at the end of the list.
It also checks that undoing Collapse All restores the previous scroll position
unless the user scrolls during expansion. These fixtures use synthetic data
without a native backend.

Open `/tests/browser/sidebar-collapse.html` to check the sidebar's worktree
disclosures frame by frame: collapsing the「WORKTREES · n」group, re-expanding
it and expanding one worktree child row must each pass through intermediate
region heights (a CSS height transition) instead of jumping
between two values, and the rows must still be in the DOM while the region
clips shut. The fixture also checks that worktree names retain their branch
prefixes and that discovered and registered worktrees share the same text
indent. It checks status icons and PR numbers from 200px to 480px.
It drives the real AiChatSidebar and reports PASS with
the sampled start/end heights and intermediate frame count; a broken version
reads `0 intermediate frames`. Static props, no app, no backend.

Open `/tests/browser/agent-prompt-menus.html` to check the composer's `#`
agent picker and `!` prompt picker against seeded stores: the agent menu
groups 我的智能体 then one section per enabled built-in division (flat when
filtering), and the prompt menu rows carry 工作区/全局 scope badges; both
end in a fixed "new" row that jumps to Settings. Generated avatars animate in
the 16px rows (the popover mounts above the viewport in this fixture, so pin
it into view before sampling a canvas twice). No app, no backend.

Open `/tests/browser/delete-confirm-popover.html` to check the session-delete
confirmation: right-clicking the thread row and picking 删除 must open a
pointer-anchored popover (not the centered modal) next to the click point
with 确认 focused; Escape and outside press cancel without deleting, 确认
fires the store's deleteSession once. Real AiChatSidebar, ThreadContextMenu
and ChatPageDialogs; only deleteSession is stubbed. No app, no backend.

Open `/tests/browser/side-panel-overlay.html` to check the right-hand file
panel on a narrow remote viewport, where it used to spill past the screen and
only render half-visible. The real ChatSidePanel renders in overlay mode
inside a 412px row (a stub panel tab stands in for files/changes, so no IPC):
its right edge must sit on the row's right edge with its left edge inside the
row, and the document must not scroll horizontally. No app, no backend.

Open `/tests/browser/cli-channel-dropdown.html` to check the composer's
provider picker with a dozen relays. The flyout must show the current channel
as one dropdown row — no provider names in the DOM until it is opened — and
the opened list must be height-capped (clientHeight ≤ 200 with a taller
scrollHeight). The header's channel filter must narrow that list to the
matching rows while holding it open, and a pick must clear the filter and
close the list. With Claude first and Codex active, a focused channel pick
must leave the Codex panel mounted and return focus to its channel trigger.
The fixture drives the real CliMenu with controlled selection state and reports
PASS/FAIL with measured heights and focus. No app, no backend.

Open `/tests/browser/branch-picker.html` to check the changes-panel branch
dropdown: filtering to `1.0.6` and clicking the `v1.0.6` row must run the
store's checkout for `v1.0.6` while the panel displays
`fix/git-changes-preview-layout` as current. Regression for the stale
`isCurrent` no-op: the cached branch list used to decide "current" from a
snapshot that lagged behind external (CLI) checkouts, silently swallowing
the click. Real ChangesPanelHeader; only the store's checkout is stubbed.
No app, no backend.

Open `/tests/browser/thinking-layout.html` to verify full live thinking text.
Click `Replay thinking` to grow from 2,100 to 8,100 characters, alternating
long wrapped paragraphs and short code-like lines. The production thinking
surface must retain `[row-000]`, never shrink from dropping earlier lines,
and eventually display the exact received text. The result reports PASS,
`prefixRetained: true`, `maxShrink: 0` and `complete: true`. Ordinary upward
movement from newly appended lines is reported separately, not treated as
proof of flicker. The existing manual fold and end-of-thinking fold setting
are unaffected by removing the live 2,000-character window.

Open `/tests/browser/send-follow.html?case=send` in a browser at 1024×800 or
larger. Each case runs automatically and reports PASS or FAIL below the chat.
Repeat with `queue`, `manual`, `grant`, `reject`, `toc`, `search`, `prepend`,
`late`, `tabs`, `empty`, `remote`, `resumed`, `compact`, `cancel` and `keyboard`.
The last six cover a first send after scrolling an empty conversation, an
observed remote turn, a background continuation, automatic compaction and
its hidden follow-up, cancellation before acknowledgement and Page Up.
These exercise the real composer, store and virtual list
with simulated send acknowledgements and streaming events. They check
the bottom gap after layout changes, search and directory navigation, and
preservation of reading position after rejection, scrolling or a tab switch.

Open `/tests/browser/tail-pin.html` for high-rate streaming scroll regression.
Click `Replay 100 chars / 144ms`: the production Markdown renderer, virtualizer,
and follow hooks receive 100-character bursts every 144ms (a synthetic burst
profile, not a measured model token rate), including Chinese, emoji, bold,
inline code and a late tool-sized row. The output must report PASS, zero tail
gaps at resize delivery, and `complete: true` after settling. Scroll upward
during replay to pause follow; `Resume follow` must return to the tail.
This checks browser layout/reveal synchronization, not native IPC latency.
Reload after changing hook implementations to avoid Fast Refresh artifacts.

Open `/tests/browser/git-performance.html` for the Git panel performance
regression. It mounts the production `ChatSidePanel` with 10,001 synthetic
changed files and mocked Git actions. Initial Files view must show zero Git
fetches and zero mounted file rows. Show changes, scroll through the list,
and verify only the visible window plus overscan is mounted. Opening a file
or staging it updates `lastAction` without touching a repository. Write a
commit draft, switch to Files or collapse the sidebar, then return: the draft
must survive, hidden rows must be removed, and the list must still scroll to
the final file. The metrics output reports requests, mounted rows and actions.

Open `/tests/browser/markdown-preview.html` to check the files-feature Markdown
preview (Streamdown) against a document covering GFM tables, heading levels,
lists, task list, blockquote, fenced code, KaTeX math, a Mermaid diagram and
inline links:
tables render with a bordered wrapper and styled header row, code blocks carry
language header + copy/download controls with `files.markdown.*` labels, the
block formula renders via KaTeX, and the Mermaid diagram stays an empty
container until scrolled into view (IntersectionObserver lazy render), then
draws the flow SVG. Links (both the external and relative `plan.md` targets)
must read as links: green with a dotted underline (`.md-preview-link`), not
body text. The `toggle search` button opens the real find bar top-right (the
preview has no header in this fixture, so use the button instead of ⌘F):
typing `退款` shows a live `n/total` count, every match gets the yellow
highlight and the current one the stronger orange, Enter / Shift+Enter walk
the matches scrolling each into view, Esc closes and clears the highlights.
No app, no backend, no saved state.

Open `/tests/browser/markdown-scroll-restore.html` for per-file scroll memory
(#1637). It mounts the real `EditorPane` for two synthetic Markdown files in
the same keep-alive surface wrappers as the file tabs, scrolls both, switches
between them through the files store, and prints `PASS`/`FAIL` with every
recorded offset. Each tab must come back to its own offset instead of the
top. It also resizes the viewport while A is hidden, scrolls up from the
new bottom, and grows the document. The preview must stay where the reader
scrolled. The fixture leaves A at its original position for screenshots.
No app, no backend, no real file or saved state.

Open `/tests/browser/plugin-detail-rail.html` to check the plugin detail page
at a desktop width (1145x731 in the verification run, with the app's 40px tab
strip and 28px status bar around the real `PluginDetailPage`): a README fence
whose single PowerShell line is 922px wide inside a 728px column must scroll
horizontally inside that column, and the expanded 22-permission rail must end
inside the viewport with its own scrollbar, so `aside.scrollTop` reaches the
链接 rows while the page stays put. Both were reported broken: the code line
painted ~190px across the rail, and the pinned 1042px rail could only be read
by scrolling the README to its end. The readout reports PASS plus the measured
boxes, `clientHeight`/`scrollHeight` and the page's scrollTop. No app shell,
no backend, no saved state.

Open `/tests/browser/auto-compact-curtain.html` for the compaction curtain:
the host's own scheduling rows — the `/compact` command and the resume nudge
the auto-compaction sends to pick a task back up — must never appear as
bubbles, no matter how the engine's transcript is replayed, and while a
compaction runs the timeline tail must be exactly one grey right-aligned
`< 正在压缩上下文 >` line (host-sent and engine-reported compactions alike)
instead of the wave indicator. The four buttons switch idle / host / engine /
resume states; the readout reports the rendered bubbles against the five
stored rows, the hint's computed colour and alignment, and PASS/FAIL. No model,
no IPC, no saved conversation.

Open `/tests/browser/plugin-spotlight.html` for the real 编辑精选轮播
(`PluginSpotlight`) over a synthetic market whose six covers span the whole
素材链: an editorial `image` (full-bleed `object-cover`), a 3600×740 and a
357×425 screenshot (original aspect, `object-contain`), icon-only, no-art at
all, and one whose cover *and* screenshot both fail. Every image is an inline
SVG data URL, so the page never touches the network. The readout asserts what
jsdom cannot: the progress bar's keyframe really is the autoplay timer
(`getAnimations().playState`), hovering pauses it *and* freezes the advance,
the shipped `motion-reduce:animate-none` declaration stops both, and no
screenshot is cropped (a `cover` would cut the two ends off the 4.86:1 status
bar and blow the 357×425 shot up into a strip). PASS/FAIL lands on
`<body data-status>` and the title. It measures animation effects in a real
browser — not CPU/GPU cost, and not the native WKWebView. Drive it with a
real-clock runner: Chrome's `--virtual-time-budget` fast-forwards `setTimeout`
without advancing CSS animation clocks, so an autoplay check under it reports a
false failure.

Open `/tests/browser/omp-custom-provider-edit.html` for the 设置 → CLI 管理 →
OMP CLI → 自定义供应商 rows. The real `PiFamilyAuthSection` renders against a
mocked `models.yml` (three providers with real field order), so the per-row
name / URL pencils can be exercised: each opens a one-line editor whose commit
writes the *whole* file back. The name pencil renames the provider **key**
(`providers.<id>`) — that key is what `omp models` lists and what the model
selector shows, and omp's schema has no provider-level `name` field — while the
URL pencil rewrites that provider's `baseUrl`. The readout prints each block's
key plus its `baseUrl` line and the write count. Checks that a rename leaves the
body (fields, comments, model list) and every sibling untouched, that a rename
onto an existing key or a blank name is refused (no write, inline error), that
an empty URL is refused, and that Escape cancels. Also measures the two pencils:
both glyph and padding are in `em`, so the name pencil must track the 14px name
line and the URL pencil the 11px code line (and the interface font / zoom with
them), not a fixed pixel box. No app, no backend, no real config file.

## CLI 模型长名称

打开 `/tests/browser/cli-model-names.html`，使用真实 `CliMenu` 与合成模型目录验证 #1477。
页面加载后自动打开菜单自检，并在 `#result` 输出 PASS/FAIL 与实测数值：模型行和展开的渠道行没有被裁切、
浮层距窗口左右边缘不少于 16px、搜索筛掉最长名称后浮层宽度和输入框横向位置不变
（浮层底部对齐，结果变少时输入框会下移，这是预期行为）、展开渠道列表或选中超长渠道不改变浮层宽度，
选中后折叠行用 `title` 提供全名。边距要在右侧空间不足时才有检验力：
用约 800px 宽的窗口打开 `?side=left`，否则浮层离窗口边缘很远，这一项必然通过。
窄于 768px 时没有浮层，自检输出 SKIP。自检结束后菜单收起，下面几项手动检查：
默认选择超长中文、emoji 和连续英文名称，名称和说明应换行，模型列表可滚动；
选择 `deepseek-v4-pro` / `deepseek-v4.1-flash` 后，页面输出应为对应的完整 ID。
切换入口位置检查浮层向左右展开，桌面宽度上限 480px，窗口缩放后不越界。
底部入口悬停或键盘聚焦应显示完整名称与 ID，打开菜单后提示消失。
390px 窄屏点击引擎行进入模型对话框，长名称不得横向溢出，发送按钮仍可见。
此页面不读取真实配置，不调用 CLI，不代表原生 WebView 验证。

## 插件设置导航

打开 `/tests/browser/settings-plugin-nav.html`，使用真实设置页和三个示例插件验证图标拖拽、尾随箭头折叠、搜索临时展开以及刷新后的状态恢复。原生 IPC 被替换，不读取用户数据；持久化仅作用于该预览源的 localStorage，不代表原生应用重启验证。

## 侧栏插件导航

打开 `/tests/browser/sidebar-plugin-nav.html`，使用真实 `SidebarPrimaryNav` 验证图标拖拽、尾随箭头折叠及刷新恢复。增减入口检查 0/1/多入口边界，点击插件中心、条目和手柄检查右侧反馈是否误触；拖动后发送取消事件检查预览回滚且存储不变。示例替换原生 IPC，只在预览源保存 localStorage，不读写真实插件或用户数据。
