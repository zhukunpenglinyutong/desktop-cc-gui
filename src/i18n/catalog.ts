import { chatMessages } from "./chat";
import { settingsMessages } from "./settings";
import { filesMessages } from "./files";
import { worktreeMessages } from "./worktree";
import { pluginsMessages } from "./plugins";
import { missionMessages } from "./mission";
import { skillsMessages } from "./skills";
import { mcpMessages } from "./mcp";

/** Each key has one owner. Supply zh, en and ko together, or a single literal
 * for a language-independent label. Return ordinary mutable i18next resources. */
export type Localize = (zh: string, en: string, ko: string) => string;

// i18next reads resource namespaces synchronously. Resolve a namespace on its
// first read, then leave an ordinary writable property for subsequent lookups.
function materializeOnRead<T extends Record<string, () => object>>(factories: T) {
  const resources = {} as { [K in keyof T]: ReturnType<T[K]> };
  for (const key of Object.keys(factories)) {
    const create = factories[key];
    const set = (value: object) => {
      Object.defineProperty(resources, key, { value, writable: true, configurable: true, enumerable: true });
      return value;
    };
    Object.defineProperty(resources, key, {
      configurable: true, enumerable: true, get: () => set(create()), set,
    });
  }
  return resources;
}

export function messages(text: Localize) {
  return materializeOnRead({
    diagnostics: () => ({
      title: text("性能诊断", "Performance diagnostics", "성능 진단"),
      open: text("查看性能诊断", "View performance diagnostics", "성능 진단 보기"),
      description: text(
        "排查卡顿时，请先开启自动性能诊断，再复现问题。应用恢复后，可复制最近 5 分钟的诊断摘要，或导出完整 JSON 文件。",
        "Turn on automatic performance diagnostics before reproducing a slowdown. Once the app recovers, copy a summary of the last 5 minutes or export the full JSON file.",
        "속도 저하 문제를 재현하기 전에 자동 성능 진단을 켜세요. 앱이 정상으로 돌아오면 최근 5분간의 진단 요약을 복사하거나 전체 JSON 파일을 내보낼 수 있습니다.",
      ),
      privacy: text(
        "仅本地记录数值和进程角色，不记录对话、代码、文件路径、命令参数或凭据，不会自动上传。",
        "Numeric metrics and process roles stay local. No conversations, code, file paths, command arguments or credentials are recorded. Nothing is uploaded automatically.",
        "수치 지표와 프로세스 역할은 로컬에만 저장됩니다. 대화, 코드, 파일 경로, 명령 인수, 인증 정보는 기록하지 않습니다. 자동으로 업로드되는 정보는 없습니다.",
      ),
      limits: text(
        "前端和原生各保留最近 5 分钟、最多 60 条采样，重启后清空；摘要不超过 12 KB。进程 CPU 以单核 100% 计，整机 CPU 以总量 100% 计；WebKit 候选不一定属于本应用，也不代表 GPU 利用率。",
        "Renderer and native history each keep up to 60 samples from the last 5 minutes and clear on restart. Summaries stay within 12 KB. Process CPU uses one core as 100%; system CPU uses the whole machine as 100%. WebKit candidates may belong to other apps and are not GPU utilization.",
        "렌더러와 네이티브 기록은 각각 최근 5분간 최대 60개의 샘플을 보관하며 재시작 시 초기화됩니다. 요약은 12 KB 이내입니다. 프로세스 CPU는 코어 하나를 100%로, 시스템 CPU는 전체 기기를 100%로 계산합니다. WebKit 후보 프로세스는 다른 앱에 속할 수 있으며 GPU 사용률을 나타내지 않습니다.",
      ),
      report: text("性能诊断摘要", "Performance diagnostic summary", "성능 진단 요약"),
      collecting: text("正在整理诊断记录…", "Collecting diagnostic history…", "진단 기록 수집 중…"),
      partial: text(
        "未取得原生采样，当前日志仅包含前端诊断，仍可复制反馈。",
        "Native samples are unavailable. This report contains renderer diagnostics only and can still be shared.",
        "네이티브 샘플을 사용할 수 없습니다. 이 보고서에는 렌더러 진단만 포함되며 공유할 수 있습니다.",
      ),
      copy: text("复制诊断摘要", "Copy diagnostic summary", "진단 요약 복사"),
      export: text("导出完整诊断文件", "Export full diagnostic file", "전체 진단 파일 내보내기"),
      saved: text("完整诊断文件已保存。", "Full diagnostic file saved.", "전체 진단 파일을 저장했습니다."),
      downloaded: text(
        "已发起下载，请在浏览器下载列表中确认。",
        "Download requested. Check your browser downloads to confirm.",
        "다운로드를 요청했습니다. 브라우저의 다운로드 목록에서 확인하세요.",
      ),
      failed: text(
        "导出失败，请重试；仍可复制诊断摘要。",
        "Export failed. Retry or copy the diagnostic summary instead.",
        "내보내기에 실패했습니다. 다시 시도하거나 진단 요약을 복사하세요.",
      ),
      enabled: text("自动性能诊断", "Automatic performance diagnostics", "자동 성능 진단"),
      toggleHint: text(
        "默认关闭，重启后会保留你的选择。关闭会停止前端和原生采样并清空记录。如需保留记录，请先导出。",
        "Off by default. Your choice is saved across restarts. Turning diagnostics off stops renderer and native sampling and clears the history. Export any records you need first.",
        "기본값은 꺼짐이며 앱을 다시 시작해도 설정이 유지됩니다. 끄면 렌더러와 네이티브 샘플 수집이 중단되고 기록이 삭제됩니다. 필요한 기록은 먼저 내보내세요.",
      ),
      disabled: text(
        "性能诊断已关闭，开启后开始记录。",
        "Diagnostics are off. Recording starts when you turn them on.",
        "성능 진단이 꺼져 있습니다. 켜면 기록이 시작됩니다.",
      ),
      saveFailed: text(
        "设置保存失败，开关仍保持原状态，请重试。",
        "Could not save the setting. The previous state is unchanged; please retry.",
        "설정을 저장하지 못했습니다. 이전 상태가 유지됩니다. 다시 시도하세요.",
      ),
      preferenceUnavailable: text(
        "正在确认诊断开关状态；若暂时不可用，请关闭本弹窗后重新打开重试。",
        "Checking the diagnostic preference. If temporarily unavailable, close and reopen this panel to retry.",
        "진단 설정을 확인하고 있습니다. 일시적으로 사용할 수 없다면 이 패널을 닫았다가 다시 열어 재시도하세요.",
      ),
      copyFailed: text(
        "复制失败，请手动选择并复制日志文本。",
        "Copy failed. Select and copy the report text manually.",
        "복사에 실패했습니다. 보고서 텍스트를 직접 선택해 복사하세요.",
      ),
      renderPanelTitle: text("渲染性能面板（react-scan）", "Render performance panel (react-scan)", "렌더링 성능 패널 (react-scan)"),
      renderPanelDescription: text(
        "在界面上叠加高亮，实时标出正在重渲染的组件及其渲染次数，用于定位对话卡顿。开关即时生效。",
        "Overlays highlights on the UI to mark the components re-rendering right now, with render counts, to help locate conversation jank. Takes effect immediately.",
        "현재 다시 렌더링되는 컴포넌트를 UI 위에 강조 표시하고 렌더링 횟수를 보여 주어 대화 화면이 버벅이는 원인을 찾도록 돕습니다. 즉시 적용됩니다.",
      ),
      renderPanelDetail: text(
        "开发级工具，仅本机诊断用。注意：打包（生产）版只能看重渲染高亮与次数，看不到每次渲染耗时；要看耗时请用开发版（pnpm dev）。",
        "Developer-level tool for local diagnostics only. Note: packaged (production) builds only show re-render highlights and counts, not per-render timings — use a development build (pnpm dev) for timings.",
        "로컬 진단 전용 개발자 도구입니다. 참고: 패키징된 프로덕션 빌드에서는 재렌더링 강조 표시와 횟수만 표시되며 개별 렌더링 시간은 표시되지 않습니다 — 시간을 확인하려면 개발 빌드(pnpm dev)를 사용하세요.",
      ),
    }),
    crash: () => ({
      title: text("CC GUI 遇到了问题", "CC GUI hit a problem", "CC GUI에 문제가 발생했습니다"),
      description: text(
        "应用界面崩溃了。下面是具体原因，可复制后反馈；重新加载通常能恢复。",
        "The interface crashed. The reason is below — copy it to report, or reload to recover.",
        "인터페이스가 비정상 종료되었습니다. 아래 원인을 복사해 보고하거나 새로고침하여 복구하세요.",
      ),
      reasonLabel: text("错误原因", "Reason", "원인"),
      details: text("技术详情", "Technical details", "기술 세부 정보"),
      reload: text("重新加载", "Reload", "새로고침"),
      copy: text("复制错误信息", "Copy details", "세부 정보 복사"),
      copied: text("已复制", "Copied", "복사됨"),
      quit: text("退出应用", "Quit app", "앱 종료"),
      continue: text("继续使用", "Keep using", "계속 사용"),
    }),
    common: () => ({
      webDisconnected: text("与桌面端的连接已断开。", "Disconnected from the desktop app.", "데스크톱 앱과의 연결이 끊어졌습니다."),
      webInvalidResponse: text(
        "桌面端返回的数据不完整或格式有误。",
        "The desktop app returned an incomplete or invalid response.",
        "데스크톱 앱의 응답이 불완전하거나 형식이 잘못되었습니다.",
      ),
      confirm: text("确认", "Confirm", "확인"),
      showPassword: text("显示明文", "Show password", "비밀번호 표시"),
      hidePassword: text("隐藏明文", "Hide password", "비밀번호 숨기기"),
      create: text("创建", "Create", "만들기"),
      save: text("保存", "Save", "저장"),
      delete: text("删除", "Delete", "삭제"),
      cancel: text("取消", "Cancel", "취소"),
      close: text("关闭", "Close", "닫기"),
      search: text("搜索", "Search", "검색"),
      loading: text("加载中…", "Loading…", "불러오는 중…"),
      error: text("错误", "Error", "오류"),
      refresh: text("刷新", "Refresh", "새로고침"),
      copied: text("已复制", "Copied", "복사됨"),
      showMainWindow: text("显示主窗口", "Show main window", "기본 창 표시"),
      quitApp: text("退出 CC GUI", "Quit CC GUI", "CC GUI 종료"),
      confirmCloseApp: text(
        "确定要退出 CC GUI 吗？退出将结束所有进行中的会话和终端。",
        "Quit CC GUI? All running sessions and terminals will be terminated.",
        "CC GUI를 종료할까요? 실행 중인 모든 세션과 터미널이 종료됩니다.",
      ),
    }),
    chat: () => chatMessages(text),
    settings: () => settingsMessages(text),
    browser: () => ({
      newTab: text("新标签页", "New Tab", "새 탭"),
      addressPlaceholder: text("输入网址或搜索", "Enter a URL or search", "URL 입력 또는 검색"),
      goBack: text("后退", "Back", "뒤로"),
      goForward: text("前进", "Forward", "앞으로"),
      reload: text("刷新", "Reload", "새로고침"),
      openExternal: text("在系统浏览器中打开", "Open in system browser", "시스템 브라우저에서 열기"),
      desktopOnly: text(
        "浏览器页签仅在桌面端可用",
        "Browser tabs are only available on desktop",
        "브라우저 탭은 데스크톱에서만 사용할 수 있습니다",
      ),
    }),
    files: () => filesMessages(text),
    git: () => ({
      changes: text("变更", "Changes", "변경 사항"),
      staged: text("已暂存", "Staged", "스테이징됨"),
      unstaged: text("未暂存", "Unstaged", "스테이징되지 않음"),
      untracked: text("未跟踪", "Untracked", "추적되지 않음"),
      stage: text("暂存", "Stage", "스테이징"),
      unstage: text("取消暂存", "Unstage", "스테이징 해제"),
      discard: text("撤销更改", "Discard changes", "변경 사항 버리기"),
      discardConfirm: text(
        "确定要撤销对“{{path}}”的更改吗？更改将无法恢复。",
        "Discard changes to \"{{path}}\"? This cannot be undone.",
        "\"{{path}}\"의 변경 사항을 버릴까요? 되돌릴 수 없습니다.",
      ),
      discardAll: text("全部撤销", "Discard all", "모두 버리기"),
      discardAllConfirm: text(
        "确定要撤销这 {{count}} 个文件的全部更改吗？更改将无法恢复。",
        "Discard all changes to {{count}} files? This cannot be undone.",
        "파일 {{count}}개의 변경 사항을 모두 버릴까요? 되돌릴 수 없습니다.",
      ),
      statusTimeout: text("读取 Git 状态超时，请重试。", "Git status timed out. Try again.", "Git 상태 조회 시간이 초과되었습니다. 다시 시도하세요."),
      commitChanged: text(
        "分支或待提交文件已变化，未提交。请核对后重试。",
        "The branch or files changed. Nothing was committed. Review your selection and try again.",
        "브랜치 또는 커밋할 파일이 변경되어 커밋하지 않았습니다. 선택 항목을 확인하고 다시 시도하세요.",
      ),
      writeBusy: text(
        "仓库正在执行其他 Git 操作，请稍后重试。",
        "Another Git operation is in progress. Try again shortly.",
        "다른 Git 작업이 진행 중입니다. 잠시 후 다시 시도하세요.",
      ),
      discardUnsafe: text(
        "文件已变化或无法安全撤销。请刷新后核对。",
        "The file changed or cannot be safely discarded. Refresh and check the changes.",
        "파일이 변경되었거나 안전하게 되돌릴 수 없습니다. 새로 고친 후 확인하세요.",
      ),
      commitIndexFailed: text(
        "提交已创建，但暂存区更新失败。请核对 Git 状态，勿重复提交。{{message}}",
        "The commit was created, but the index update failed. Check Git status before committing again. {{message}}",
        "커밋은 생성되었지만 인덱스 업데이트에 실패했습니다. 다시 커밋하기 전에 Git 상태를 확인하세요. {{message}}",
      ),
      commitUnstageConfirm: text(
        "提交所选变更会取消暂存 {{count}} 个未勾选的文件，工作区文件保持原样。继续提交吗？",
        "Committing your selection will unstage {{count}} unselected file(s) without changing the working tree. Continue?",
        "선택 항목을 커밋하면 선택하지 않은 파일 {{count}}개의 스테이징이 해제됩니다. 작업 폴더의 파일은 변경되지 않습니다. 계속할까요?",
      ),
      stageAll: text("全部暂存", "Stage all", "모두 스테이징"),
      unstageAll: text("全部取消暂存", "Unstage all", "모두 스테이징 해제"),
      collapseGroup: text("折叠{{title}}", "Collapse {{title}}", "{{title}} 접기"),
      expandGroup: text("展开{{title}}", "Expand {{title}}", "{{title}} 펼치기"),
      collapseFolder: text("折叠文件夹{{name}}", "Collapse folder {{name}}", "{{name}} 폴더 접기"),
      expandFolder: text("展开文件夹{{name}}", "Expand folder {{name}}", "{{name}} 폴더 펼치기"),
      commit: text("提交", "Commit", "커밋"),
      commitMessage: text("提交信息…", "Commit message…", "커밋 메시지…"),
      push: text("推送", "Push", "푸시"),
      pull: text("拉取", "Pull", "풀"),
      branch: text("分支", "Branch", "브랜치"),
      newBranch: text("新建分支", "New branch", "새 브랜치"),
      branchNamePlaceholder: text("分支名称", "Branch name", "브랜치 이름"),
      searchBranches: text("搜索分支…", "Search branches…", "브랜치 검색…"),
      noMatchingBranches: text("无匹配分支", "No matching branches", "일치하는 브랜치 없음"),
      remoteBranch: text("远程分支", "Remote branch", "원격 브랜치"),
      back: text("返回", "Back", "뒤로"),
      notARepo: text(
        "当前工作区不是 Git 仓库",
        "Current workspace is not a git repository",
        "현재 작업공간은 Git 저장소가 아닙니다",
      ),
      initRepo: text("初始化 Git 仓库", "Initialize Git repository", "Git 저장소 초기화"),
      unsafeRepo: text(
        "Git 仓库所有权不受信任：{{message}}。请将该目录加入 safe.directory（git config --global --add safe.directory <路径>），或以当前用户身份重新打开/克隆。",
        "The git repository's ownership is not trusted: {{message}}. Add the directory to safe.directory (git config --global --add safe.directory <path>), or reopen/clone it as the current user.",
        "Git 저장소 소유권이 신뢰되지 않습니다: {{message}}. 해당 디렉터리를 safe.directory에 추가하거나(git config --global --add safe.directory <경로>), 현재 사용자로 다시 열거나 클론하세요.",
      ),
      openFailed: text(
        "无法打开 Git 仓库：{{message}}",
        "Could not open the git repository: {{message}}",
        "Git 저장소를 열 수 없습니다: {{message}}",
      ),
      retryStatus: text("重试", "Try again", "다시 시도"),
      diffTooLarge: text("Diff 过大，已截断", "Diff too large, truncated", "차이가 너무 커서 일부만 표시합니다"),
      diffUnavailable: text(
        "暂时无法显示差异，请重新点击变更列表中的文件。",
        "The diff is unavailable. Click the file in Changes to try again.",
        "변경 내용을 표시할 수 없습니다. 변경 목록에서 파일을 다시 클릭하세요.",
      ),
      noChanges: text("没有变更", "No changes", "변경 사항 없음"),
      uncommittedChanges: text("个未提交变更", "uncommitted changes", "커밋하지 않은 변경 사항"),
      newFile: text("新文件", "New", "새 파일"),
      deleted: text("已删除", "Deleted", "삭제됨"),
      imageBefore: text("修改前", "Before", "변경 전"),
      imageAfter: text("修改后", "After", "변경 후"),
      viewAsTree: text("切换为树状视图", "View as tree", "트리로 보기"),
      viewAsList: text("切换为列表视图", "View as list", "목록으로 보기"),
      commitWithCount: text("提交 ({{count}})", "Commit ({{count}})", "커밋 ({{count}})"),
      selectedCount: text("已选 {{count}} 项", "{{count}} selected", "{{count}}개 선택됨"),
    }),
    worktree: () => worktreeMessages(text),
    statusbar: () => ({
      performance: text("性能", "Performance", "성능"),
      perfDetail: text("内存 {{mb}} MB · CPU {{cpu}}%", "Memory {{mb}} MB · CPU {{cpu}}%", "메모리 {{mb}} MB · CPU {{cpu}}%"),
      zoomOut: text("缩小", "Zoom out", "축소"),
      zoomIn: text("放大", "Zoom in", "확대"),
      resetZoom: text("重置缩放", "Reset zoom", "배율 초기화"),
      syncing: text(
        "正在同步 {{pct}}% ({{done}}/{{total}})",
        "Syncing {{pct}}% ({{done}}/{{total}})",
        "동기화 중 {{pct}}% ({{done}}/{{total}})",
      ),
      synced: text("已同步", "Synced", "동기화됨"),
      syncNow: text("同步历史", "Sync history", "기록 동기화"),
    }),
    openApp: () => ({
      openFailedTitle: text("打开失败", "Could not open", "열 수 없습니다"),
      openFailed: text(
        "无法在 {{target}} 中打开：{{message}}",
        "Could not open in {{target}}: {{message}}",
        "{{target}}에서 열 수 없습니다: {{message}}",
      ),
      openIn: text("在 {{target}} 中打开", "Open in {{target}}", "{{target}}에서 열기"),
      more: text("更多", "More", "더 보기"),
      terminal: text("终端", "Terminal", "터미널"),
      showInHeader: text("在顶栏显示", "Show in header", "헤더에 표시"),
      collapsePanel: text("收起侧边栏", "Collapse sidebar", "사이드바 접기"),
      expandPanel: text("展开侧边栏", "Expand sidebar", "사이드바 펼치기"),
      addProgram: {
        add: text("添加程序", "Add program", "프로그램 추가"),
        name: text("名称", "Name", "이름"),
        namePlaceholder: text("例如 Notepad++", "e.g. Notepad++", "예: Notepad++"),
        executable: text("可执行文件", "Executable", "실행 파일"),
        executablePlaceholder: text("程序路径或点击浏览", "/path/to/program or browse", "/path/to/program 또는 찾아보기"),
        browse: text("浏览…", "Browse…", "찾아보기…"),
        pickExecutable: text("选择程序可执行文件", "Select the program executable", "프로그램 실행 파일 선택"),
      },
      removeProgram: text("删除程序", "Remove program", "프로그램 제거"),
    }),
    launchScript: () => ({
      title: text("启动脚本", "Startup Script", "시작 스크립트"),
      run: text("运行启动脚本", "Run startup script", "시작 스크립트 실행"),
      set: text("设置启动脚本", "Set startup script", "시작 스크립트 설정"),
      new: text("新建", "New", "새로 만들기"),
      newTitle: text("新建启动脚本", "New Startup Script", "새 시작 스크립트"),
      label: text("可选标签", "Optional label", "레이블 (선택 사항)"),
      placeholder: text("例如 npm run dev", "e.g. npm run dev", "예: npm run dev"),
      hint: text(
        "保存后点击顶栏运行按钮一键执行；清空内容并保存可删除该脚本。",
        "Save, then use the run button in the header to execute it. Clear the text and save to delete the script.",
        "저장한 뒤 헤더의 실행 버튼으로 실행하세요. 스크립트를 삭제하려면 내용을 지우고 저장하세요.",
      ),
      runFailed: text(
        "启动脚本运行失败：{{message}}",
        "Failed to run the startup script: {{message}}",
        "시작 스크립트 실행 실패: {{message}}",
      ),
    }),
    changelog: () => ({
      title: text("版本更新", "Release Notes", "릴리스 노트"),
      newVersion: text("新版本", "New version", "새 버전"),
    }),
    terminal: () => ({
      toggle: text("终端", "Terminal", "터미널"),
      newTerminal: text("新建终端", "New terminal", "새 터미널"),
      closeTerminal: text("关闭终端", "Close terminal", "터미널 닫기"),
      hidePanel: text("收起终端面板", "Hide terminal panel", "터미널 패널 숨기기"),
      resizePanel: text("拖拽调整终端面板高度", "Drag to resize terminal panel", "드래그하여 터미널 패널 크기 조절"),
      tabTitle: text("终端 {{index}}", "Terminal {{index}}", "터미널 {{index}}"),
      failed: text("终端启动失败：{{message}}", "Failed to start terminal: {{message}}", "터미널 시작 실패: {{message}}"),
      copy: text("复制", "Copy", "복사"),
    }),
    time: () => ({
      now: text("刚刚", "now", "지금"),
      minutes: text("{{count}}分钟", "{{count}}m", "{{count}}분"),
      hours: text("{{count}}小时", "{{count}}h", "{{count}}시간"),
      days: text("{{count}}天", "{{count}}d", "{{count}}일"),
    }),
    plugins: () => pluginsMessages(text),
    commands: () => ({
      paletteTitle: text("命令面板", "Command palette", "명령 팔레트"),
      placeholder: text("输入命令…", "Type a command…", "명령 입력…"),
      empty: text("没有匹配的命令", "No matching commands", "일치하는 명령이 없습니다"),
      openSettings: text("打开设置", "Open Settings", "설정 열기"),
      openSettingsKeywords: text(
        "settings,preferences,shezhi,设置",
        "settings,preferences,shezhi,设置",
        "설정,환경설정,shezhi,设置",
      ),
      openPlugins: text("插件管理", "Plugin Manager", "플러그인 관리자"),
      openPluginsKeywords: text(
        "plugins,extensions,chajian,插件",
        "plugins,extensions,chajian,插件",
        "플러그인,확장 기능,chajian,插件",
      ),
      openMarketplace: text("打开插件市场", "Open Plugin Marketplace", "플러그인 마켓플레이스 열기"),
      openMarketplaceKeywords: text(
        "marketplace,store,market,shichang,市场,插件市场",
        "marketplace,store,market,shichang,市场,插件市场",
        "마켓플레이스,스토어,마켓,shichang,市场,插件市场",
      ),
      openReleaseNotes: text("查看版本更新说明", "View Release Notes", "릴리스 노트 보기"),
      openReleaseNotesKeywords: text(
        "release notes,changelog,update,gengxin,banben,更新,版本更新",
        "release notes,changelog,update,gengxin,banben,更新,版本更新",
        "릴리스 노트,변경 내역,업데이트,gengxin,banben,更新,版本更新",
      ),
      toggleSidePanel: text("切换右侧面板", "Toggle Side Panel", "측면 패널 표시/숨기기"),
      toggleSidePanelKeywords: text(
        "panel,side panel,files,changes,cebianlan,面板",
        "panel,side panel,files,changes,cebianlan,面板",
        "패널,측면 패널,파일,변경 사항,cebianlan,面板",
      ),
      toggleSidebar: text("切换侧边栏", "Toggle Sidebar", "사이드바 표시/숨기기"),
      toggleSidebarKeywords: text("sidebar,sessions,cebian,侧边栏", "sidebar,sessions,cebian,侧边栏", "사이드바,세션,cebian,侧边栏"),
      exportSessionMarkdown: text(
        "导出当前会话为 Markdown",
        "Export Current Session as Markdown",
        "현재 세션을 Markdown으로 내보내기",
      ),
      exportSessionMarkdownKeywords: text(
        "export,markdown,md,share,daochu,导出,会话,分享",
        "export,markdown,md,share,daochu,导出,会话,分享",
        "내보내기,마크다운,markdown,md,export,share,daochu,导出",
      ),
      openShortcutsGuide: text("快捷键指南", "Keyboard Shortcuts", "키보드 단축키"),
      openShortcutsGuideKeywords: text(
        "shortcuts,keyboard,hotkeys,kuaijiejian,快捷键,键盘",
        "shortcuts,keyboard,hotkeys,kuaijiejian,快捷键,键盘",
        "단축키,키보드,바로 가기 키,kuaijiejian,快捷键,键盘",
      ),
    }),
    shortcuts: () => ({
      sectionTitle: text("快捷键", "Shortcuts", "단축키"),
      sectionDesc: text(
        "自定义全局键盘快捷键，点击按键框后按下新组合即可修改",
        "Customize global keyboard shortcuts — click a key box and press the new combination",
        "전역 키보드 단축키를 사용자 지정하세요 — 키 상자를 클릭하고 새 키 조합을 누르세요",
      ),
      searchPlaceholder: text("搜索快捷键…", "Search shortcuts…", "단축키 검색…"),
      empty: text("没有匹配的快捷键", "No matching shortcuts", "일치하는 단축키가 없습니다"),
      recordHint: text("按下快捷键…", "Press shortcut…", "단축키를 누르세요…"),
      recordPlaceholder: text("点击后按下新快捷键", "Click, then press the new shortcut", "클릭한 다음 새 단축키를 누르세요"),
      notSet: text("未设置", "Not set", "미설정"),
      clear: text("清除", "Clear", "지우기"),
      clearTooltip: text(
        "清除（Backspace/Delete），Esc 取消录制",
        "Clear (Backspace/Delete), Esc to cancel recording",
        "지우기 (Backspace/Delete), Esc로 입력 취소",
      ),
      reset: text("重置", "Reset", "초기화"),
      resetAll: text("全部重置为默认", "Reset all to defaults", "모두 기본값으로 초기화"),
      conflict: text("与「{{action}}」冲突", "Conflicts with \"{{action}}\"", "\"{{action}}\"과(와) 충돌합니다"),
      groups: {
        sessions: text("会话", "Sessions", "세션"),
        app: text("应用", "App", "앱"),
        panels: text("面板", "Panels", "패널"),
        editor: text("编辑器", "Editor", "편집기"),
        view: text("视图", "View", "보기"),
      },
      actions: {
        newSession: text("新建会话", "New session", "새 세션"),
        interrupt: text("中断当前运行", "Interrupt current run", "현재 실행 중단"),
        commandPalette: text("命令面板", "Command palette", "명령 팔레트"),
        sidebarSearch: text("侧边栏搜索", "Sidebar search", "사이드바 검색"),
        chatSearch: text("搜索内容", "Search content", "내용 검색"),
        closeTab: text("关闭标签页", "Close tab", "탭 닫기"),
        openSettings: text("打开设置", "Open settings", "설정 열기"),
        toggleSidebar: text("切换侧边栏", "Toggle sidebar", "사이드바 표시/숨기기"),
        toggleSidePanel: text("切换右侧面板", "Toggle side panel", "측면 패널 표시/숨기기"),
        toggleTerminal: text("切换终端", "Toggle terminal", "터미널 표시/숨기기"),
        saveFile: text("保存文件", "Save file", "파일 저장"),
        zoomIn: text("界面放大", "Zoom in", "확대"),
        zoomOut: text("界面缩小", "Zoom out", "축소"),
        zoomReset: text("重置界面缩放", "Reset zoom", "확대/축소 초기화"),
      },
      guide: {
        title: text("快捷键指南", "Keyboard Shortcuts", "키보드 단축키"),
        description: text(
          "当前生效的键盘快捷键，可在设置中自定义",
          "Currently active keyboard shortcuts; customizable in Settings",
          "현재 활성화된 키보드 단축키입니다. 설정에서 변경할 수 있습니다",
        ),
        openSettings: text("自定义快捷键", "Customize shortcuts", "단축키 사용자 지정"),
        sendMessage: text("发送消息", "Send message", "메시지 보내기"),
        insertNewline: text("插入换行", "Insert newline", "줄바꿈 삽입"),
        composerGroup: text("输入框", "Composer", "입력창"),
      },
    }),
    mission: () => missionMessages(text),
    skills: () => skillsMessages(text),
    mcp: () => mcpMessages(text),
  });
}

export type Messages = ReturnType<typeof messages>;
