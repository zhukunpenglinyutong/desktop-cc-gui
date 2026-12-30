import { create, type StoreApi } from "zustand";
import { readStoredJson, writeStored } from "@/lib/storage";
import { textFingerprint } from "./fingerprint";
import { findTranslationLanguage } from "./languages";
import {
  buildTranslationPrompt,
  chunkMarkdown,
  isCodeOnly,
  parseTranslationOutput,
  type TranslationSection,
} from "./prompt";
import {
  runTranslationPrompt,
  TranslationCancelledError,
  type TranslationExecution,
} from "./runner";

/**
 * 插件介绍译文的本地缓存（localStorage）与翻译任务。
 *
 * 两类译文分开存：
 * - 摘要：名称 + 简介（精选插件另含精选语与推荐语），列表、精选卡、详情页
 *   页头共用；页头「翻译列表」按批生成，单个插件的翻译顺带生成。
 * - README：详情页正文，长文分块翻译后拼接。
 * 每条译文附原文指纹；原文变化后对不上即标为过期，过期译文仍可查看，直到
 * 用户重新翻译或切回原文。
 *
 * 显示语言是全局的：选了某种语言，所有已有该语言译文的插件都显示译文，
 * 没有译文的保持原文。运行中的任务与错误只在内存里。
 */

const STORAGE_KEY = "ccgui.plugin-translations.v1";
/** 摘要很短：索引规模 × 语言数也远低于此上限。 */
export const MAX_SUMMARIES = 3000;
/** README 译文可能有几十 KB：按翻译时间淘汰最旧的。 */
export const MAX_READMES = 40;
/** 列表翻译每轮的插件数：输入输出都保持在一屏左右的长度。 */
export const LIST_BATCH_SIZE = 15;

export interface SummarySource {
  name: string;
  description: string;
  /** 精选卡的一句话卖点；非精选插件为 null。 */
  tagline: string | null;
  /** 精选卡的推荐语；没有则 null。 */
  note: string | null;
}

interface TranslationMeta {
  pluginId: string;
  language: string;
  /** 原文指纹（summaryFingerprint / textFingerprint）。 */
  hash: string;
  engine: string;
  model: string | null;
  translatedAt: number;
}

export interface SummaryTranslation extends TranslationMeta, SummarySource {}

export interface ReadmeTranslation extends TranslationMeta {
  text: string;
}

interface PersistedTranslations {
  summaries: Record<string, SummaryTranslation>;
  readmes: Record<string, ReadmeTranslation>;
  /** 当前显示的译文语言；null = 显示原文。 */
  displayLanguage: string | null;
  /** 上次选的目标语言，菜单里预选它。 */
  lastLanguage: string | null;
  /** 设置 → 插件翻译：固定的引擎与模型。 */
  preference: TranslationPreference;
}

/**
 * 翻译用哪个引擎/模型。`engine === null` = 跟随当前会话（会话引擎不能零
 * 工具运行时退到第一个可用的受支持引擎）；`model === null` = 引擎默认模型。
 * 渠道不单独选：沿用该引擎当前生效的渠道，与聊天一致。
 */
export interface TranslationPreference {
  engine: string | null;
  model: string | null;
}

export const DEFAULT_TRANSLATION_PREFERENCE: TranslationPreference = { engine: null, model: null };

export type TranslationErrorReason = "failed" | "unparsable";

export interface TranslationJobError {
  reason: TranslationErrorReason;
  /** 引擎/IPC 原始报错（failed 时），用于提示的 title。 */
  detail?: string;
  /** A list refresh can repair the summary, but never a failed README. */
  includesReadme?: true;
}

export interface TranslationJob {
  controller: AbortController;
  /** 已完成 / 总轮次（列表按插件数计，单个插件按轮次计）。 */
  done: number;
  total: number;
}

interface TranslationStore extends PersistedTranslations {
  jobs: Record<string, TranslationJob>;
  errors: Record<string, TranslationJobError>;
  translatePlugin: (args: {
    pluginId: string;
    language: string;
    summary: SummarySource;
    /**
     * null：插件没有 README，只翻摘要并清掉旧的 README 译文；undefined：README
     * 现在拿不到（拉取失败），只翻摘要，已有的 README 译文原样保留。
     */
    readme: string | null | undefined;
    /** 懒加载原文。先登记任务，等待来源时也能取消或切换显示语言。 */
    loadReadme?: () => Promise<string | undefined>;
    execution: TranslationExecution;
  }) => Promise<void>;
  translateList: (args: {
    language: string;
    items: { pluginId: string; summary: SummarySource }[];
    execution: TranslationExecution;
  }) => Promise<void>;
  cancel: (jobKey: string) => void;
  /** 切换显示语言；null = 切回原文。 */
  setDisplayLanguage: (language: string | null) => void;
  /** 设置页改引擎/模型；换引擎时模型回到默认（模型 id 属于具体引擎）。 */
  setPreference: (preference: TranslationPreference) => void;
  dismissError: (jobKey: string) => void;
}

export function translationKey(pluginId: string, language: string): string {
  return `${pluginId}\u0000${language}`;
}
export function listJobKey(language: string): string {
  return `list\u0000${language}`;
}
export function pluginJobKey(pluginId: string, language: string): string {
  return `plugin\u0000${pluginId}\u0000${language}`;
}

export function summaryFingerprint(source: SummarySource): string {
  return textFingerprint(
    JSON.stringify([
      source.name.trim(),
      source.description.trim(),
      source.tagline?.trim() || null,
      source.note?.trim() || null,
    ]),
  );
}

export type TranslationFreshness = "fresh" | "stale";

export function summaryFreshness(
  entry: SummaryTranslation,
  source: SummarySource,
): TranslationFreshness {
  return entry.hash === summaryFingerprint(source) ? "fresh" : "stale";
}

/**
 * README 译文是否还对得上原文。`readme === undefined` 表示 README 当前
 * 未知（加载中或拉取失败）：不因一次网络失败把译文判成过期。
 */
export function readmeFreshness(
  entry: ReadmeTranslation,
  readme: string | null | undefined,
): TranslationFreshness {
  if (readme === undefined) return "fresh";
  if (readme === null) return "stale";
  return entry.hash === textFingerprint(readme) ? "fresh" : "stale";
}

// ----------------------------------------------------------------- storage

function isMeta(v: Record<string, unknown>): boolean {
  return (
    typeof v.pluginId === "string" &&
    typeof v.language === "string" &&
    typeof v.hash === "string" &&
    typeof v.engine === "string" &&
    (v.model === null || typeof v.model === "string") &&
    typeof v.translatedAt === "number"
  );
}

function isSummary(value: unknown): value is SummaryTranslation {
  if (typeof value !== "object" || value === null) return false;
  const v = value as Record<string, unknown>;
  return (
    isMeta(v) &&
    typeof v.name === "string" &&
    typeof v.description === "string" &&
    (v.tagline === null || typeof v.tagline === "string") &&
    (v.note === null || typeof v.note === "string")
  );
}

function isReadme(value: unknown): value is ReadmeTranslation {
  if (typeof value !== "object" || value === null) return false;
  const v = value as Record<string, unknown>;
  return isMeta(v) && typeof v.text === "string";
}

function rebuild<T extends TranslationMeta>(
  raw: unknown,
  guard: (value: unknown) => value is T,
): Record<string, T> {
  const out: Record<string, T> = {};
  if (typeof raw !== "object" || raw === null) return out;
  for (const value of Object.values(raw as Record<string, unknown>)) {
    if (guard(value)) out[translationKey(value.pluginId, value.language)] = value;
  }
  return out;
}

function validLanguage(value: unknown): string | null {
  return typeof value === "string" && findTranslationLanguage(value) ? value : null;
}

/** 存储里的引擎/模型偏好：形状不对就回到「跟随会话 + 默认模型」。 */
function validPreference(value: unknown): TranslationPreference {
  if (typeof value !== "object" || value === null) return DEFAULT_TRANSLATION_PREFERENCE;
  const v = value as Record<string, unknown>;
  const text = (raw: unknown): string | null =>
    typeof raw === "string" && raw.trim() ? raw.trim() : null;
  const engine = text(v.engine);
  return { engine, model: engine ? text(v.model) : null };
}

function readPersisted(): PersistedTranslations {
  return (
    readStoredJson(STORAGE_KEY, (value): PersistedTranslations | null => {
      if (typeof value !== "object" || value === null) return null;
      const v = value as Record<string, unknown>;
      return {
        summaries: rebuild(v.summaries, isSummary),
        readmes: rebuild(v.readmes, isReadme),
        displayLanguage: validLanguage(v.displayLanguage),
        lastLanguage: validLanguage(v.lastLanguage),
        preference: validPreference(v.preference),
      };
    }) ?? {
      summaries: {},
      readmes: {},
      displayLanguage: null,
      lastLanguage: null,
      preference: DEFAULT_TRANSLATION_PREFERENCE,
    }
  );
}

function persist(state: PersistedTranslations): void {
  writeStored(
    STORAGE_KEY,
    JSON.stringify({
      summaries: state.summaries,
      readmes: state.readmes,
      displayLanguage: state.displayLanguage,
      lastLanguage: state.lastLanguage,
      preference: state.preference,
    }),
  );
}

/** 写入若干条并按上限淘汰最旧的。 */
export function withEntries<T extends TranslationMeta>(
  current: Record<string, T>,
  entries: T[],
  max: number,
): Record<string, T> {
  const next = { ...current };
  for (const entry of entries) next[translationKey(entry.pluginId, entry.language)] = entry;
  const keys = Object.keys(next);
  if (keys.length > max) {
    keys
      .sort((a, b) => next[a].translatedAt - next[b].translatedAt)
      .slice(0, keys.length - max)
      .forEach((key) => delete next[key]);
  }
  return next;
}

function without<T>(record: Record<string, T>, key: string): Record<string, T> {
  if (!(key in record)) return record;
  const next = { ...record };
  delete next[key];
  return next;
}

// ----------------------------------------------------------------- prompts

function summarySections(pluginId: string, summary: SummarySource): TranslationSection[] {
  const sections: TranslationSection[] = [{ key: `name:${pluginId}`, text: summary.name }];
  if (summary.description.trim()) {
    sections.push({ key: `description:${pluginId}`, text: summary.description });
  }
  if (summary.tagline?.trim()) sections.push({ key: `tagline:${pluginId}`, text: summary.tagline });
  if (summary.note?.trim()) sections.push({ key: `note:${pluginId}`, text: summary.note });
  return sections;
}

function summaryFromSections(
  pluginId: string,
  summary: SummarySource,
  sections: Record<string, string>,
): SummarySource {
  const pick = (field: string, original: string | null): string | null =>
    original?.trim() ? sections[`${field}:${pluginId}`]?.trim() || original : original;
  return {
    name: pick("name", summary.name) ?? summary.name,
    description: pick("description", summary.description) ?? summary.description,
    tagline: pick("tagline", summary.tagline),
    note: pick("note", summary.note),
  };
}

class UnparsableOutputError extends Error {}

/**
 * 一起译出才算数的几段：列表里一个插件一组，单个插件翻译时每轮一组。
 * 组内缺任何一段，这一组就不写进缓存。
 */
type SectionGroup = TranslationSection[];

function groupMissing(group: SectionGroup, translated: Record<string, string>): boolean {
  return group.some((section) => !translated[section.key]);
}

/** 组内每一段都与原文一字不差：模型把「复述标记」当成了全部任务。 */
function groupEchoed(group: SectionGroup, translated: Record<string, string>): boolean {
  return group.every((section) => translated[section.key]?.trim() === section.text.trim());
}

/** 漏译、空译或整组原样抄回：这一组要单独重问一次。 */
function needsRetry(group: SectionGroup, translated: Record<string, string>): boolean {
  return groupMissing(group, translated) || groupEchoed(group, translated);
}

/**
 * 跑一轮。输出整体解析不了（截断、没有任何标记、全空）时返回空结果：所有组
 * 都算没译出，由调用方决定重问还是报错。
 */
async function translateOnce(
  execution: TranslationExecution,
  groups: SectionGroup[],
  languageEnglish: string,
  signal: AbortSignal,
): Promise<Record<string, string>> {
  const sections = groups.flat();
  const prompt = buildTranslationPrompt(sections, languageEnglish);
  const output = await runTranslationPrompt(execution, prompt, signal);
  const parsed = parseTranslationOutput(output, sections.map((section) => section.key));
  return parsed.ok ? parsed.sections : {};
}

/**
 * 单个插件的一轮必须完整：没译出或原样抄回就重问一次，仍缺段就整体失败，
 * 不写半截译文。第二次仍一字不差就接受——原文多半本来就是目标语言。
 */
async function translateGroup(
  execution: TranslationExecution,
  group: SectionGroup,
  languageEnglish: string,
  signal: AbortSignal,
): Promise<Record<string, string>> {
  let translated = await translateOnce(execution, [group], languageEnglish, signal);
  if (needsRetry(group, translated)) {
    translated = { ...translated, ...(await translateOnce(execution, [group], languageEnglish, signal)) };
  }
  if (groupMissing(group, translated)) throw new UnparsableOutputError("missingSections");
  return translated;
}

function errorFor(error: unknown): TranslationJobError {
  if (error instanceof UnparsableOutputError) return { reason: "unparsable" };
  return { reason: "failed", detail: error instanceof Error ? error.message : String(error) };
}

// ------------------------------------------------------------------- store

type TranslationApi = Pick<StoreApi<TranslationStore>, "getState" | "setState">;
type PluginRequest = Parameters<TranslationStore["translatePlugin"]>[0];
type ListRequest = Parameters<TranslationStore["translateList"]>[0];
type ListItem = ListRequest["items"][number];

function translationTasks({ getState: get, setState: set }: TranslationApi) {
  // 列表和详情共用摘要缓存，但两种任务的 key 不同。每条摘要只接受最后
  // 一次请求的结果。任务结束后删除自己的占位，旧任务也不会重新获得写权。
  const summaryOwners = new Map<string, AbortController>();
  const ownsSummary = (key: string, controller: AbortController) => summaryOwners.get(key) === controller;
  const release = (controller: AbortController) => {
    for (const [key, owner] of summaryOwners) {
      if (owner === controller) summaryOwners.delete(key);
    }
  };

  const begin = (key: string, total: number, summaryKeys: string[]): AbortController => {
    const previous = get().jobs[key];
    if (previous) {
      release(previous.controller);
      previous.controller.abort();
    }
    const controller = new AbortController();
    for (const summaryKey of summaryKeys) summaryOwners.set(summaryKey, controller);
    set((s) => ({
      jobs: { ...s.jobs, [key]: { controller, done: 0, total } },
      errors: without(s.errors, key),
    }));
    return controller;
  };
  /** 只有仍是本任务时才更新：被替换掉的旧任务晚到的结果不能覆盖新状态。 */
  const owns = (key: string, controller: AbortController): boolean =>
    get().jobs[key]?.controller === controller;
  const progress = (key: string, controller: AbortController, done: number, total?: number): void => {
    if (!owns(key, controller)) return;
    set((s) => ({
      jobs: { ...s.jobs, [key]: { controller, done, total: total ?? s.jobs[key].total } },
    }));
  };
  const finish = (key: string, controller: AbortController, error: unknown | null, includesReadme = false): void => {
    if (!owns(key, controller)) return;
    release(controller);
    set((s) => ({
      jobs: without(s.jobs, key),
      errors:
        error === null || error instanceof TranslationCancelledError
          ? s.errors
          : { ...s.errors, [key]: includesReadme ? { ...errorFor(error), includesReadme: true } : errorFor(error) },
    }));
  };

  const cancel = (key: string) => {
    const job = get().jobs[key];
    if (!job) return;
    release(job.controller);
    job.controller.abort();
    set((s) => ({ jobs: without(s.jobs, key) }));
  };

  // A user can switch languages or return to the original while a translation
  // is in flight. The late result is cached, without changing that selection.
  let displayRevision = 0;
  const reserveDisplay = () => ++displayRevision;
  const isLatestDisplay = (revision: number) => revision === displayRevision;
  const showLanguage = (language: string | null): void => {
    reserveDisplay();
    set(language === null ? { displayLanguage: null } : { displayLanguage: language, lastLanguage: language });
    persist(get());
  };
  return { begin, owns, ownsSummary, progress, finish, cancel, showLanguage, reserveDisplay, isLatestDisplay, get, set };
}

type TranslationTasks = ReturnType<typeof translationTasks>;

function savePlugin(
  tasks: TranslationTasks,
  { pluginId, language, summary, readme, execution }: PluginRequest,
  first: Record<string, string>,
  parts: string[],
  displayRevision: number,
  controller: AbortController,
) {
  const meta = {
    pluginId,
    language,
    engine: execution.engine,
    model: execution.model,
    translatedAt: Date.now(),
  };
  const summaryEntry: SummaryTranslation = {
    ...meta,
    ...summaryFromSections(pluginId, summary, first),
    hash: summaryFingerprint(summary),
  };
  tasks.set((s) => ({
    ...(tasks.isLatestDisplay(displayRevision) ? { displayLanguage: language, lastLanguage: language } : {}),
    // A newer list may own this summary. Only the detail task writes README.
    summaries: tasks.ownsSummary(translationKey(pluginId, language), controller)
      ? withEntries(s.summaries, [summaryEntry], MAX_SUMMARIES)
      : s.summaries,
    readmes:
      readme === undefined
        ? s.readmes
        : readme === null
          ? without(s.readmes, translationKey(pluginId, language))
          : withEntries(
              s.readmes,
              [{ ...meta, text: parts.join("\n\n"), hash: textFingerprint(readme) }],
              MAX_READMES,
            ),
  }));
  persist(tasks.get());
}

async function translatePlugin(tasks: TranslationTasks, request: PluginRequest) {
  const { pluginId, language, summary, execution } = request;
  const { begin, owns, progress, finish } = tasks;
  const target = findTranslationLanguage(language);
  if (!target) return;
  const key = pluginJobKey(pluginId, language);
  const displayRevision = tasks.reserveDisplay();
  const summaryKey = translationKey(pluginId, language);
  const controller = begin(key, 1, [summaryKey]);
  let includesReadme = false;
  try {
    const readme = request.readme === undefined && request.loadReadme
      ? await request.loadReadme()
      : request.readme;
    if (!owns(key, controller)) return;
    includesReadme = !!readme?.trim();
    const chunks = readme ? chunkMarkdown(readme) : [];
    if (chunks.length > 1) progress(key, controller, 0, chunks.length);

    // 第一轮：摘要 + README 第一块；之后每轮一块。整块都是代码的块照原样
    // 保留，不交给模型（模型只会原样抄回，还要白白重问一次）。
    const first = await translateGroup(
      execution,
      [
        ...summarySections(pluginId, summary),
        ...(chunks.length && !isCodeOnly(chunks[0]) ? [{ key: "readme:0", text: chunks[0] }] : []),
      ],
      target.english,
      controller.signal,
    );
    const parts = chunks.length ? [first["readme:0"] ?? chunks[0]] : [];
    for (let i = 1; i < chunks.length; i += 1) {
      if (!owns(key, controller)) return;
      progress(key, controller, i);
      if (isCodeOnly(chunks[i])) {
        parts.push(chunks[i]);
        continue;
      }
      const next = await translateGroup(
        execution,
        [{ key: `readme:${i}`, text: chunks[i] }],
        target.english,
        controller.signal,
      );
      parts.push(next[`readme:${i}`]);
    }
    if (!owns(key, controller)) return;
    savePlugin(tasks, { ...request, readme }, first, parts, displayRevision, controller);
    finish(key, controller, null);
  } catch (error) {
    const relevant = includesReadme || tasks.ownsSummary(summaryKey, controller);
    finish(key, controller, relevant ? error : null, includesReadme);
  }
}

const groupOf = ({ pluginId, summary }: ListItem): SectionGroup => summarySections(pluginId, summary);

/** 每批立即落盘，后续取消或失败时仍保留已完成的部分。 */
function saveBatch(
  { set, get, ownsSummary }: TranslationTasks,
  { language, execution }: ListRequest,
  controller: AbortController,
  items: ListItem[],
  sections: Record<string, string>,
) {
  const done = items.filter(({ pluginId }) => ownsSummary(translationKey(pluginId, language), controller));
  if (done.length === 0) return;
  const translatedAt = Date.now();
  set((s) => ({
    summaries: withEntries(
      s.summaries,
      done.map(({ pluginId, summary }) => ({
        pluginId,
        language,
        engine: execution.engine,
        model: execution.model,
        translatedAt,
        ...summaryFromSections(pluginId, summary, sections),
        hash: summaryFingerprint(summary),
      })),
      MAX_SUMMARIES,
    ),
    // A new summary resolves a row failure, not the separate README request.
    errors: done.reduce((errors, { pluginId }) => {
      const key = pluginJobKey(pluginId, language);
      return errors[key]?.includesReadme ? errors : without(errors, key);
    }, s.errors),
  }));
  persist(get());
}

async function translateList(tasks: TranslationTasks, request: ListRequest) {
  const { language, items, execution } = request;
  const { get, showLanguage, begin, owns, progress, finish } = tasks;
  const target = findTranslationLanguage(language);
  if (!target) return;
  const key = listJobKey(language);
  // 只翻没有译文或译文已过期的：已有的新鲜译文不重复花调用。
  const todo = items.filter(({ pluginId, summary }) => {
    const cached = get().summaries[translationKey(pluginId, language)];
    return !cached || summaryFreshness(cached, summary) === "stale";
  });
  showLanguage(language);
  if (todo.length === 0) return;
  const controller = begin(key, todo.length, todo.map(({ pluginId }) => translationKey(pluginId, language)));
  const stillRequested = ({ pluginId }: ListItem) => tasks.ownsSummary(translationKey(pluginId, language), controller);
  let skipped = 0;
  try {
    for (let i = 0; i < todo.length; i += LIST_BATCH_SIZE) {
      const batch = todo.slice(i, i + LIST_BATCH_SIZE);
      const first = await translateOnce(execution, batch.map(groupOf), target.english, controller.signal);
      if (!owns(key, controller)) return;
      // 第一次就完整的插件先落盘：重问失败或被取消时它们照样保留。
      const again = batch.filter((item) => stillRequested(item) && needsRetry(groupOf(item), first));
      saveBatch(tasks, request, controller, batch.filter((item) => !again.includes(item)), first);
      if (again.length > 0) {
        // 漏译、空译或原样抄回的插件单独重问一次；第二次仍一字不差就接受。
        const retried = await translateOnce(execution, again.map(groupOf), target.english, controller.signal);
        if (!owns(key, controller)) return;
        const merged = { ...first, ...retried };
        // 仍没译全的插件不写缓存：保持「缺译文」，下次「翻译列表」再补。
        const pending = again.filter(stillRequested);
        const complete = pending.filter((item) => !groupMissing(groupOf(item), merged));
        skipped += pending.length - complete.length;
        saveBatch(tasks, request, controller, complete, merged);
      }
      progress(key, controller, i + batch.length);
    }
    finish(key, controller, skipped > 0 ? new UnparsableOutputError("missingSections") : null);
  } catch (error) {
    finish(key, controller, error);
  }
}

export const usePluginTranslationStore = create<TranslationStore>()((set, get) => {
  const tasks = translationTasks({ getState: get, setState: set });
  return {
    ...readPersisted(),
    jobs: {},
    errors: {},

    translatePlugin: (request) => translatePlugin(tasks, request),
    translateList: (request) => translateList(tasks, request),
    cancel: tasks.cancel,
    setDisplayLanguage: (language) => {
      if (language !== null && !findTranslationLanguage(language)) return;
      tasks.showLanguage(language);
    },

    setPreference: (preference) => {
      set({ preference: validPreference(preference) });
      persist(get());
    },

    dismissError: (jobKey) => set((s) => ({ errors: without(s.errors, jobKey) })),
  };
});
