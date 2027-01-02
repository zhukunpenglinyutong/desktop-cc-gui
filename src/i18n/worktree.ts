import type { Localize } from "./catalog";

export function worktreeMessages(text: Localize) {
  return {
    // 侧栏
    // Sidebar
    groupLabel: text("Worktrees · {{count}}", "Worktrees · {{count}}", "워크트리 · {{count}}"),
    mainCheckout: text("主工作区", "Main workspace", "기본 작업 공간"),
    detached: text("分离 HEAD", "Detached", "분리된 HEAD"),
    detachedHint: text(
      "当前停在某次提交上，没有跟随分支。",
      "HEAD points directly to a commit and is not on a branch.",
      "현재 HEAD는 브랜치에 연결되지 않고 특정 커밋을 직접 가리킵니다.",
    ),
    badgeDetails: text("查看详情（{{status}}）", "Show details for {{status}}", "{{status}} 세부 정보 보기"),
    reviewingShort: text("在审", "Rev", "검토"),
    unlisted: text("Git 未列出", "Not in Git", "Git 목록에 없음"),
    unlistedHint: text(
      "Git 已不再列出这个目录，已登记的会话仍保留。",
      "Git no longer lists this directory. Its sessions are still available.",
      "Git 목록에서 이 디렉터리가 사라졌습니다. 기존 세션은 그대로 유지됩니다.",
    ),
    addExisting: text("添加", "Add", "추가"),
    addExistingHint: text("将已有 Worktree 添加到侧栏", "Add existing worktree to the sidebar", "기존 워크트리를 사이드바에 추가"),
    checkoutChanged: text(
      "Worktree 或工作区登记已变化，请重新展开工作区后再试。",
      "The worktree or its registration changed. Collapse and reopen the workspace to check again.",
      "워크트리 또는 등록 정보가 변경되었습니다. 작업 공간을 접었다가 다시 열어 주세요.",
    ),
    attachFailed: text(
      "添加 Worktree 失败。{{message}}",
      "Could not add the worktree. {{message}}",
      "워크트리를 추가할 수 없습니다. {{message}}",
    ),
    attachRefreshFailed: text(
      "Worktree 已登记，工作区列表更新失败。请重新加载应用。",
      "The worktree was added, but the workspace list could not be updated. Reload the app.",
      "워크트리를 등록했지만 작업 공간 목록을 업데이트하지 못했습니다. 앱을 다시 로드해 주세요.",
    ),
    newWorktree: text("新建 Worktree…", "New Worktree…", "새 워크트리…"),
    deleteWorktree: text("删除 Worktree…", "Delete Worktree…", "워크트리 삭제…"),
    showInFinder: text("在访达中显示", "Reveal in Finder", "Finder에서 보기"),
    prBadge: "PR #{{number}}",
    prBadgeShort: "#{{number}}",
    missingDirectory: text("目录已丢失", "Directory missing", "디렉터리 없음"),
    missingDirectoryHint: text(
      "该 worktree 的目录在磁盘上不存在，可从侧栏移除登记",
      "The worktree's directory no longer exists on disk; you can remove the entry from the sidebar",
      "워크트리 디렉터리가 디스크에 더 이상 없습니다. 사이드바에서 항목을 제거할 수 있습니다",
    ),
    // 创建对话框
    // Create dialog
    createTitle: text("新建 Worktree", "New Worktree", "새 워크트리"),
    createBasedOn: text("基于仓库 {{name}}", "From repository {{name}}", "기준 저장소 {{name}}"),
    tabFromPr: text("从 PR 创建", "From PR", "PR에서 생성"),
    tabNewBranch: text("新分支", "New branch", "새 브랜치"),
    tabExistingBranch: text("已有分支", "Existing branch", "기존 브랜치"),
    prInputLabel: text("PR 编号或链接", "PR number or link", "PR 번호 또는 링크"),
    prInputPlaceholder: text(
      "1842 或 https://github.com/owner/repo/pull/1842",
      "1842 or https://github.com/owner/repo/pull/1842",
      "1842 또는 https://github.com/owner/repo/pull/1842",
    ),
    prInputHint: text(
      "支持 PR 号、#1842 或完整链接；fork 的 PR 同样适用",
      "Accepts a PR number, #1842, or a full link; fork PRs work too",
      "PR 번호, #1842 또는 전체 링크 입력 가능. 분기 저장소의 PR도 지원합니다",
    ),
    prPreviewDegraded: text(
      "PR #{{number}} · {{repo}} · 将通过 pull/{{number}}/head 获取",
      "PR #{{number}} · {{repo}} · fetched via pull/{{number}}/head",
      "PR #{{number}} · {{repo}} · pull/{{number}}/head로 가져옴",
    ),
    prPreviewAuthor: text(
      "{{author}} 想合并到 {{base}}",
      "{{author}} wants to merge into {{base}}",
      "{{author}}님이 {{base}}에 병합하려고 합니다",
    ),
    prPreviewBranch: text("分支名将为 {{branch}}", "Branch will be {{branch}}", "생성될 브랜치: {{branch}}"),
    prBranchSuffixHint: text(
      "带三位随机后缀，避免与本地残留的同名分支冲突",
      "Includes a 3-digit random suffix to avoid clashing with stale local branches",
      "남아 있는 로컬 브랜치와 충돌하지 않도록 임의의 3자리 접미사를 붙입니다",
    ),
    prStateMerged: text("已合并", "Merged", "병합됨"),
    prStateClosed: text("已关闭", "Closed", "닫힘"),
    branchLabel: text("分支名", "Branch name", "브랜치 이름"),
    branchPlaceholder: "feature/parallel-review",
    baseLabel: text("基于（base）", "Base", "기준"),
    baseHint: text(
      "下拉可搜索本地与远程分支；选远程分支时创建前先 fetch",
      "Search local and remote branches; a remote ref is fetched before creating",
      "로컬 및 원격 브랜치를 검색합니다. 원격 참조는 생성 전에 가져옵니다",
    ),
    existingBranchLabel: text("选择分支", "Select branch", "브랜치 선택"),
    existingBranchPlaceholder: text("搜索本地或远程分支…", "Search local or remote branches…", "로컬 또는 원격 브랜치 검색…"),
    checkoutsUnavailable: text(
      "无法确认分支占用情况。{{message}}",
      "Could not check which branches are in use. {{message}}",
      "사용 중인 브랜치를 확인할 수 없습니다. {{message}}",
    ),
    existingBranchOccupied: text("已被 worktree 占用", "Already checked out in a worktree", "이미 워크트리에서 체크아웃됨"),
    locationLabel: text("位置", "Location", "위치"),
    locationHint: text(
      "默认放在仓库同级的 <repo>-worktrees/ 目录下，可修改",
      "Defaults to a sibling <repo>-worktrees/ directory; editable",
      "기본값은 같은 상위 폴더의 <repo>-worktrees/ 디렉터리이며 수정할 수 있습니다",
    ),
    openSessionAfter: text(
      "创建后打开新会话（AI 立刻在该 worktree 里开工）",
      "Open a new session after creation (the AI starts right in this worktree)",
      "생성 후 새 세션 열기 (AI가 이 워크트리에서 바로 시작합니다)",
    ),
    createSubmit: text("创建 Worktree", "Create Worktree", "워크트리 생성"),
    createSubmitShortcut: text("创建 Worktree ⌘↵", "Create Worktree ⌘↵", "워크트리 생성 ⌘↵"),
    invalidPrInput: text(
      "输入不是有效的 PR 号或 GitHub PR 链接",
      "Not a valid PR number or GitHub PR link",
      "올바른 PR 번호 또는 GitHub PR 링크가 아닙니다",
    ),
    invalidBranchName: text(
      "分支名不符合 git 规范",
      "Branch name is not a valid git ref",
      "브랜치 이름이 유효한 Git 참조가 아닙니다",
    ),
    branchConflict: text(
      "分支 {{branch}} 已存在，请换一个名字",
      "Branch {{branch}} already exists; pick another name",
      "브랜치 {{branch}}가 이미 있습니다. 다른 이름을 선택하세요",
    ),
    dirConflict: text(
      "目标目录已存在，请换一个位置",
      "Target directory already exists; pick another location",
      "대상 디렉터리가 이미 있습니다. 다른 위치를 선택하세요",
    ),
    notGitHub: text(
      "该仓库的 origin 不是 GitHub 地址，请改用「已有分支」",
      "The repository's origin is not a GitHub remote; use \"Existing branch\" instead",
      "저장소의 origin이 GitHub 원격 저장소가 아닙니다. \"기존 브랜치\"를 사용하세요",
    ),
    resolving: text("正在解析 PR…", "Resolving PR…", "PR 확인 중…"),
    // 进度行
    // Progress row
    progressValidate: text("正在校验 {{branch}}…", "Validating {{branch}}…", "{{branch}} 검증 중…"),
    progressFetch: text("正在 fetch {{detail}}…", "Fetching {{detail}}…", "{{detail}} 가져오는 중…"),
    progressAdd: text("正在创建 worktree…", "Creating worktree…", "워크트리 생성 중…"),
    progressRegister: text("正在注册工作区…", "Registering workspace…", "작업공간 등록 중…"),
    cancelCreate: text("取消创建", "Cancel creation", "생성 취소"),
    createFailed: text("{{branch}} 创建失败", "Failed to create {{branch}}", "{{branch}} 생성 실패"),
    retryCreate: text("重试", "Retry", "다시 시도"),
    dismissRow: text("关闭", "Dismiss", "닫기"),
    // 错误分类（errorKind → 文案）
    // Error kinds
    errorPrNotFound: text(
      "PR 不存在、已关闭且 ref 被清理，或远端不是 GitHub",
      "The PR does not exist, was closed with its ref cleaned up, or the remote is not GitHub",
      "PR이 없거나, 닫힌 뒤 참조가 정리되었거나, 원격 저장소가 GitHub가 아닙니다",
    ),
    errorFetchFailed: text(
      "fetch 失败，请检查网络后重试",
      "Fetch failed; check your network and retry",
      "가져오지 못했습니다. 네트워크를 확인하고 다시 시도하세요",
    ),
    errorBranchExists: text(
      "分支已存在，请换一个名字",
      "Branch already exists; pick another name",
      "브랜치가 이미 있습니다. 다른 이름을 선택하세요",
    ),
    errorDirExists: text("目标目录已存在", "Target directory already exists", "대상 디렉터리가 이미 있습니다"),
    errorBranchCheckedOut: text(
      "该分支已被另一个 worktree 检出",
      "The branch is already checked out in another worktree",
      "브랜치가 이미 다른 워크트리에서 체크아웃되어 있습니다",
    ),
    errorBranchNotFound: text("分支不存在", "Branch does not exist", "브랜치가 없습니다"),
    errorBaseNotFound: text("base 分支不存在", "Base branch does not exist", "기준 브랜치가 없습니다"),
    errorNotARepo: text(
      "当前工作区不是 Git 仓库",
      "Current workspace is not a git repository",
      "현재 작업공간은 Git 저장소가 아닙니다",
    ),
    errorInvalidBranch: text(
      "分支名不符合 git 规范",
      "Branch name is not a valid git ref",
      "브랜치 이름이 유효한 Git 참조가 아닙니다",
    ),
    errorRegisterFailed: text(
      "Worktree 已创建但登记失败。重试会先核对目录和分支，再补登记。",
      "The worktree was created but registration failed. Retry to verify the directory and branch before registering it.",
      "워크트리는 생성되었지만 등록하지 못했습니다. 다시 시도하면 디렉터리와 브랜치를 확인한 뒤 등록합니다.",
    ),
    errorSparseCheckoutEmpty: text(
      "仓库启用了 sparse-checkout（稀疏检出）且规则排除了全部文件，未检出任何内容；请先执行 git sparse-checkout disable 或调整规则后重试",
      "The repository's sparse-checkout rules exclude every file, so nothing was checked out; run git sparse-checkout disable (or adjust the rules) and retry",
      "저장소의 sparse-checkout 규칙이 모든 파일을 제외하여 체크아웃된 파일이 없습니다. git sparse-checkout disable을 실행하거나 규칙을 조정한 뒤 다시 시도하세요",
    ),
    errorUnknown: text("创建失败，请重试", "Creation failed; please retry", "생성하지 못했습니다. 다시 시도하세요"),
    // 删除对话框
    // Delete dialog
    deleteTitle: text("删除 Worktree「{{branch}}」？", "Delete Worktree \"{{branch}}\"?", "워크트리 \"{{branch}}\"를 삭제할까요?"),
    deleteUncommitted: text(
      "{{count}} 个文件有未提交变更（{{samples}}）",
      "{{count}} files have uncommitted changes ({{samples}})",
      "파일 {{count}}개에 커밋하지 않은 변경 사항이 있습니다 ({{samples}})",
    ),
    deleteUnpushed: text(
      "{{count}} 个提交未推送到远端",
      "{{count}} commits have not been pushed",
      "푸시하지 않은 커밋이 {{count}}개 있습니다",
    ),
    deleteUnmerged: text(
      "Git 判断分支 {{branch}} 未合入 {{base}}，普通删除会保留分支。变基或压缩合并后也可能出现此提示。",
      "Git reports that {{branch}} is not merged into {{base}} and will refuse a normal deletion. This can also happen after a rebase or squash merge.",
      "Git에서 {{branch}} 브랜치가 {{base}}에 병합되지 않은 것으로 판단해 일반 삭제를 거부합니다. 리베이스나 스쿼시 병합 후에도 이 메시지가 표시될 수 있습니다.",
    ),
    deleteCheckedOutElsewhere: text(
      "分支 {{branch}} 也在 {{path}} 中使用，只能删除当前 Worktree。",
      "Branch {{branch}} is also in use at {{path}}. Only this worktree can be deleted.",
      "{{path}}에서도 {{branch}} 브랜치를 사용 중이므로 현재 워크트리만 삭제할 수 있습니다.",
    ),
    deleteDetachedSaved: text(
      "当前处于分离 HEAD 状态，其他分支或标签仍指向此提交或其后续提交。",
      "HEAD is detached. Another branch or tag still contains this commit.",
      "HEAD가 분리되어 있습니다. 다른 브랜치 또는 태그에 이 커밋이 포함되어 있습니다.",
    ),
    deleteNoUpstream: text(
      "无法确认推送状态，请先检查上游分支。",
      "Push status is unknown. Check the upstream branch first.",
      "푸시 상태를 확인할 수 없습니다. 업스트림 브랜치를 확인하세요.",
    ),
    deleteMergeUnknown: text(
      "无法确认合并状态，将保留分支。",
      "Merge status is unknown. The branch will be kept.",
      "병합 상태를 확인할 수 없어 브랜치를 유지합니다.",
    ),
    deleteDetached: text(
      "没有分支或标签保留当前的分离 HEAD 提交。删除后可能无法找回此提交。",
      "No branch or tag contains this detached HEAD commit. You may lose it if you delete the worktree.",
      "현재 분리된 HEAD 커밋을 포함하는 브랜치나 태그가 없습니다. 삭제하면 이 커밋을 복구하지 못할 수 있습니다.",
    ),
    deleteUnknown: text(
      "无法确认 Worktree 的当前状态。删除时会保留本地分支。",
      "Unable to verify the worktree’s current state. Local branches will be kept.",
      "워크트리의 현재 상태를 확인할 수 없습니다. 로컬 브랜치는 유지됩니다.",
    ),
    deleteSwitched: text(
      "当前检出的分支已变为 {{branch}}。只删除 Worktree，保留所有分支。",
      "The checked-out branch is now {{branch}}. Only the worktree will be removed. All branches will be kept.",
      "현재 체크아웃된 브랜치는 {{branch}}입니다. 워크트리만 삭제하고 모든 브랜치는 유지합니다.",
    ),
    deleteLocked: text(
      "此 Worktree 已锁定，确认后将强制删除。",
      "This worktree is locked. Confirming will force its removal.",
      "이 워크트리는 잠겨 있습니다. 확인하면 강제로 삭제됩니다.",
    ),
    deleteLockedReason: text(
      "此 Worktree 已锁定（{{reason}}），确认后将强制删除。",
      "This worktree is locked ({{reason}}). Confirming will force its removal.",
      "이 워크트리는 잠겨 있습니다({{reason}}). 확인하면 강제로 삭제됩니다.",
    ),
    deleteUnregisterHint: text(
      "仅移除登记会保留目录和分支。",
      "Removing only the registration keeps the directory and branch.",
      "등록만 해제하면 디렉터리와 브랜치는 유지됩니다.",
    ),
    deleteExternalHint: text(
      "确认后将从磁盘删除上面的目录，目录内未提交的改动会丢失。",
      "This will delete the directory shown above from disk. Any uncommitted changes in it will be lost.",
      "위 디렉터리가 디스크에서 삭제됩니다. 디렉터리 안의 커밋하지 않은 변경 사항은 사라집니다.",
    ),
    deleteUnregisterOnly: text("仅移除登记", "Remove registration only", "등록만 해제"),
    deleteChanged: text(
      "Worktree 状态已变化或无法确认，已停止删除。请重新检查。",
      "Worktree status changed or could not be verified. Removal stopped. Check again.",
      "Worktree 상태가 변경되었거나 확인할 수 없어 삭제를 중단했습니다. 다시 확인하세요.",
    ),
    deleteClean: text(
      "没有未提交或未推送的改动。",
      "No uncommitted or unpushed changes.",
      "커밋하지 않았거나 푸시하지 않은 변경 사항이 없습니다.",
    ),
    deleteBusyWarning: text(
      "该 worktree 有进行中的会话或终端任务。",
      "This worktree has running sessions or terminal tasks.",
      "이 워크트리에 실행 중인 세션이나 터미널 작업이 있습니다.",
    ),
    deleteBranchOption: text("同时删除本地分支 {{branch}}", "Also delete local branch {{branch}}", "로컬 브랜치 {{branch}}도 삭제"),
    deleteBranchHint: text(
      "此分支已合入 {{base}}。不会删除远程分支。",
      "This branch is merged into {{base}}. Remote branches will be kept.",
      "이 브랜치는 {{base}}에 병합되었습니다. 원격 브랜치는 삭제하지 않습니다.",
    ),
    forceDeleteBranchOption: text(
      "强制删除本地分支 {{branch}}",
      "Force-delete local branch {{branch}}",
      "로컬 브랜치 {{branch}} 강제 삭제",
    ),
    forceDeleteBranchHint: text(
      "强制删除后，未合并的提交可能丢失。不会删除远程分支。",
      "You may lose unmerged commits. Remote branches will be kept.",
      "강제 삭제하면 병합되지 않은 커밋을 잃을 수 있습니다. 원격 브랜치는 삭제하지 않습니다.",
    ),
    deleteSessionsKept: text(
      "会话历史保存在引擎侧，删目录不丢；日后重新注册该目录时会重新出现。",
      "Session history lives on the engine side and survives deletion; it resurfaces if this directory is registered again.",
      "세션 기록은 엔진에 저장되어 삭제 후에도 유지됩니다. 이 디렉터리를 다시 등록하면 다시 표시됩니다.",
    ),
    deleteParentMissing: text(
      "父工作区已不在侧栏中，无法定位主仓库执行 git 清理；仅移除登记，目录与分支保持不变。",
      "The parent workspace is no longer in the sidebar, so the main repository cannot be located for git cleanup; only the registration is removed — the directory and branch stay untouched.",
      "상위 작업공간이 사이드바에 없어 Git 정리에 필요한 기본 저장소를 찾을 수 없습니다. 등록만 제거되며 디렉터리와 브랜치는 그대로 유지됩니다.",
    ),
    deleteUnregisterSubmit: text("移除登记", "Remove registration", "등록 제거"),
    deleteSubmit: text("删除 Worktree", "Delete Worktree", "워크트리 삭제"),
    deleteSubmitWithBranch: text("删除 Worktree 和分支", "Delete Worktree and branch", "워크트리와 브랜치 삭제"),
    deleteSubmitWithForcedBranch: text(
      "删除 Worktree 并强制删除分支",
      "Delete worktree and force-delete branch",
      "워크트리 삭제 및 브랜치 강제 삭제",
    ),
    deleteOrphanNote: text(
      "已在 git 中注销；目录已尝试一并删除。",
      "Unregistered from git; the directory was removed as well.",
      "Git 등록을 해제했으며 디렉터리도 제거했습니다.",
    ),
    branchConfigError: text(
      "Worktree 和本地分支 {{branch}} 已删除，但未能清理分支配置。\n{{message}}",
      "Worktree and local branch {{branch}} removed. Could not clean up the branch configuration.\n{{message}}",
      "워크트리와 로컬 브랜치 {{branch}}를 삭제했지만 브랜치 설정을 정리하지 못했습니다.\n{{message}}",
    ),
    branchKeptCheckedOut: text(
      "Worktree 已删除。其他工作树正在使用分支 {{branch}}，已保留该分支。",
      "Worktree removed. Branch {{branch}} was kept because another worktree is using it.",
      "워크트리를 삭제했습니다. 다른 워크트리에서 사용 중인 {{branch}} 브랜치는 유지했습니다.",
    ),
    branchKeptInUse: text(
      "Worktree 已删除。分支 {{branch}} 仍在 {{path}} 中使用，已保留该分支。",
      "Worktree removed. Branch {{branch}} was kept because it is still in use at {{path}}.",
      "워크트리를 삭제했습니다. {{path}}에서 사용 중인 {{branch}} 브랜치는 유지했습니다.",
    ),
    branchKeptUnmerged: text(
      "Worktree 已删除。分支 {{branch}} 未合入 {{base}}，Git 已保留该分支。",
      "Worktree removed. Git kept branch {{branch}} because it is not merged into {{base}}.",
      "워크트리를 삭제했습니다. {{branch}} 브랜치가 {{base}}에 병합되지 않아 Git에서 해당 브랜치를 유지했습니다.",
    ),
    branchKeptChanged: text(
      "Worktree 已删除。分支 {{branch}} 的状态已变化或无法核实，已停止删除分支。",
      "Worktree removed. Deletion of branch {{branch}} stopped because its state changed or could not be verified.",
      "워크트리를 삭제했습니다. {{branch}} 브랜치 상태가 변경되었거나 확인할 수 없어 브랜치 삭제를 중단했습니다.",
    ),
    branchKeptGitError: text(
      "Worktree 已删除。删除本地分支 {{branch}} 时 Git 报错。\n{{message}}",
      "Worktree removed. Git reported an error while deleting local branch {{branch}}.\n{{message}}",
      "워크트리를 삭제했습니다. 로컬 브랜치 {{branch}} 삭제 중 Git 오류가 발생했습니다.\n{{message}}",
    ),
    branchKeptUnknown: text(
      "Worktree 已删除。本地分支 {{branch}} 未能删除，请检查分支状态。",
      "Worktree removed. Could not delete local branch {{branch}}. Check its status.",
      "워크트리를 삭제했습니다. 로컬 브랜치 {{branch}}를 삭제할 수 없습니다. 브랜치 상태를 확인하세요.",
    ),
    // 级联提示
    // Cascade prompt
    cascadeTitle: text(
      "该工作区包含 {{count}} 个 Worktree",
      "This workspace contains {{count}} worktrees",
      "이 작업공간에 워크트리 {{count}}개가 있습니다",
    ),
    cascadeMessage: text(
      "移除「{{name}}」将一并移除这些 worktree 的侧栏登记（不删除磁盘目录；删除目录请逐个走「删除 Worktree」流程）：",
      "Removing \"{{name}}\" also removes these worktree entries from the sidebar (their directories stay on disk; delete directories via \"Delete Worktree\" one by one):",
      "\"{{name}}\"을 제거하면 사이드바에서 다음 워크트리 항목도 제거됩니다 (디렉터리는 디스크에 유지됩니다. \"워크트리 삭제\"로 디렉터리를 하나씩 삭제하세요):",
    ),
    cascadeConfirm: text("一并移除", "Remove all", "모두 제거"),
    cascadeArchiveMessage: text(
      "「{{name}}」包含 {{count}} 个 worktree 子工作区，归档会一并隐藏它们（目录与 git 登记不受影响）。",
      "\"{{name}}\" contains {{count}} worktree children; archiving hides them together (directories and git registrations are unaffected).",
      "\"{{name}}\"에 하위 워크트리 {{count}}개가 있습니다. 보관하면 함께 숨겨집니다 (디렉터리와 Git 등록에는 영향이 없습니다).",
    ),
    cascadeArchiveConfirm: text("一并归档", "Archive all", "모두 보관"),
  };
}
