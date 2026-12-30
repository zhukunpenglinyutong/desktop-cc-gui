import { useState } from "react";
import { useTranslation } from "react-i18next";
import type { LucideIcon } from "lucide-react";
import CircleDot from "lucide-react/dist/esm/icons/circle-dot";
import Github from "lucide-react/dist/esm/icons/github";
import Tag from "lucide-react/dist/esm/icons/tag";
import SquareArrowOutUpRight from "lucide-react/dist/esm/icons/square-arrow-out-up-right";
import type { PluginInfo } from "@/lib/ipc";
import { openExternal } from "@/lib/platform";
import { githubAvatarUrl } from "@/lib/github-avatar";
import { isOfficialPlugin, OFFICIAL_PLUGIN_LOGIN } from "./catalog";
import { formatInstallCount } from "./install-count";
import { PluginAvatar } from "./PluginAvatar";
import { describePermission } from "./permissions";
import { CredentialConsentControl } from "./CredentialConsentControl";
import type { PluginDetailModel } from "./plugin-detail-model";

// `w-fit`: the rail is a flex column, so a badge without it stretches across
// the whole 272px rail and reads as a filled row instead of a chip.
const OFFICIAL_BADGE =
  "w-fit shrink-0 rounded-md bg-status-purple-background px-1.5 py-0.5 text-xs text-status-purple-text";
const RAIL_LABEL = "text-caption-1-regular text-text-tertiary";
const RAIL_VALUE = "text-body-2-regular text-text-primary";
const LINK_BUTTON =
  "flex w-fit cursor-pointer items-center gap-1.5 text-body-2-regular text-text-brand-secondary hover:underline";

/**
 * Right-hand rail. It sticks under the detail header and, because its rows can
 * be taller than the window (a 22-permission plugin after 展开全部), it scrolls
 * inside that box: a pinned rail without a height bound pushed its 链接 rows
 * below the viewport, where only scrolling the README to its end revealed them.
 * 10.5rem: session tab strip 2.5 + hub header 3 + status bar 1.75 + sticky
 * top 1.5 + bottom gap 1.75. The rail scrolls from there, so taller window
 * chrome costs a few pixels of that gap instead of hiding rows.
 */
const RAIL =
  "flex flex-col gap-5 lg:sticky lg:top-6 lg:self-start lg:max-h-[calc(100dvh-10.5rem)] lg:overflow-y-auto lg:overscroll-contain lg:border-l lg:border-separator-border lg:pl-6";

/** One label + value block in the right-hand rail. */
function RailRow({ label, children }: { label: string; children: React.ReactNode }) {
  return (
    <div className="flex flex-col gap-1.5">
      <span className={RAIL_LABEL}>{label}</span>
      {children}
    </div>
  );
}

/**
 * One destination in the rail's 链接 row. The leading icon names the target
 * surface (the GitHub mark, a release tag, an issue dot) so the three links
 * stay tellable apart at a glance; the trailing arrow keeps the "leaves the
 * app" meaning that predates the icons.
 */
function ExternalLink({ icon: Icon, label, url }: { icon: LucideIcon; label: string; url: string }) {
  return (
    <button type="button" onClick={() => openExternal(url)} className={LINK_BUTTON}>
      <Icon className="size-3.5 shrink-0" aria-hidden />
      {label}
      <SquareArrowOutUpRight className="size-3.5 shrink-0" aria-hidden />
    </button>
  );
}

/**
 * Developer identity in the rail. First-party plugins show the official badge
 * instead of the account: it is the publisher, not a person to credit. The
 * badge still links to that brand account, so the publisher stays reachable
 * without printing the login next to it. For third-party plugins, when the
 * index resolves a GitHub account (`githubLoginFor`: the indexed `author`, or
 * the repo owner when `author` is only a display name) the whole avatar + name
 * chip links to that profile; a display name alone stays inert text rather
 * than pointing at a guessed URL.
 */
function AuthorChip({
  author,
  login,
  official,
}: {
  author: string;
  login: string | null;
  official: boolean;
}) {
  const { t } = useTranslation();
  if (official) {
    const profile = login || OFFICIAL_PLUGIN_LOGIN;
    return (
      <button
        type="button"
        title={t("plugins.hub.authorGithub", { login: profile })}
        onClick={() => openExternal(`https://github.com/${profile}`)}
        className="w-fit cursor-pointer rounded-md outline-none transition-[filter] hover:brightness-95 focus-visible:ring-2 focus-visible:ring-border-focus-ring motion-reduce:transition-none"
      >
        <span className={OFFICIAL_BADGE}>{t("plugins.hub.official")}</span>
      </button>
    );
  }
  const label = author || login || "";
  const chip = (
    <>
      {label && (
        <PluginAvatar
          id={label}
          name={label}
          src={login ? githubAvatarUrl(login, 20) : null}
          size={20}
          shape="circle"
        />
      )}
      <span className="truncate">{label || "—"}</span>
    </>
  );

  if (!login) return <span className="flex min-w-0 items-center gap-2">{chip}</span>;
  return (
    <button
      type="button"
      title={t("plugins.hub.authorGithub", { login })}
      onClick={() => openExternal(`https://github.com/${login}`)}
      className="flex w-fit max-w-full min-w-0 cursor-pointer items-center gap-2 outline-none hover:underline focus-visible:ring-2 focus-visible:ring-border-focus-ring"
    >
      {chip}
    </button>
  );
}

/**
 * Grants in the rail: the count is always visible, the first four read as
 * sentences, and the rest stay one click away — collapsed by default so a
 * 20-permission plugin doesn't push everything else out of the rail.
 */
function PermissionList({ permissions }: { permissions: string[] }) {
  const { t } = useTranslation();
  const [expanded, setExpanded] = useState(false);

  if (permissions.length === 0) {
    return <span className={RAIL_VALUE}>{t("plugins.hub.permissionsEmpty")}</span>;
  }
  const visible = expanded ? permissions : permissions.slice(0, 4);

  return (
    <div className="flex flex-col gap-1.5">
      <span className={RAIL_VALUE}>
        {t("plugins.hub.permissionsCount", { n: permissions.length })}
      </span>
      <ul className="flex flex-col gap-1">
        {visible.map((permission) => {
          const label = describePermission(permission);
          return (
            <li
              key={permission}
              className="flex items-start gap-2 text-body-2-regular text-text-secondary"
            >
              <span
                aria-hidden
                className="mt-2 size-1 shrink-0 rounded-full bg-foreground-icon-secondary"
              />
              {permission === "limits.read" ? (
                <div className="flex flex-col gap-0.5">
                  {t(label.key, label.params ?? {})}
                  <CredentialConsentControl />
                </div>
              ) : (
                t(label.key, label.params ?? {})
              )}
            </li>
          );
        })}
      </ul>
      {permissions.length > 4 && (
        <button
          type="button"
          aria-expanded={expanded}
          onClick={() => setExpanded((current) => !current)}
          className="w-fit cursor-pointer text-body-2-regular text-text-brand-secondary hover:underline"
        >
          {expanded
            ? t("plugins.hub.permissionsCollapse")
            : t("plugins.hub.permissionsExpand", { n: permissions.length })}
        </button>
      )}
    </div>
  );
}

function RepositoryLinks({ repo }: { repo: string }) {
  const { t } = useTranslation();
  return (
    <RailRow label={t("plugins.hub.infoLinks")}>
      <div className="flex flex-col items-start gap-1.5">
        <ExternalLink
          icon={Github}
          label={t("plugins.hub.repo")}
          url={`https://github.com/${repo}`}
        />
        <ExternalLink
          icon={Tag}
          label={t("plugins.hub.releases")}
          url={`https://github.com/${repo}/releases`}
        />
        <ExternalLink
          icon={CircleDot}
          label={t("plugins.hub.issues")}
          url={`https://github.com/${repo}/issues`}
        />
      </div>
    </RailRow>
  );
}

/** Sticky metadata/permissions/links rail. */
export function PluginDetailRail({
  model,
  installed,
}: {
  model: PluginDetailModel;
  installed?: PluginInfo;
}) {
  const { t, i18n } = useTranslation();
  return (
    <aside className={RAIL}>
      <RailRow label={t("plugins.hub.author")}>
        <AuthorChip
          author={model.author}
          login={model.authorLogin}
          official={isOfficialPlugin({ author: model.author, repo: model.repo })}
        />
      </RailRow>

      {model.category && (
        <RailRow label={t("plugins.hub.infoCategory")}>
          <span className={RAIL_VALUE}>{t(`plugins.hub.categories.${model.category}`)}</span>
        </RailRow>
      )}

      {model.tier && (
        <RailRow label={t("plugins.hub.tier")}>
          <span className={RAIL_VALUE}>
            {t(
              model.tier === "declarative"
                ? "plugins.hub.tierDeclarative"
                : "plugins.hub.tierJs",
            )}
          </span>
        </RailRow>
      )}

      {(model.version || installed) && (
        <RailRow label={t("plugins.hub.version")}>
          <span className={RAIL_VALUE}>v{model.version}</span>
        </RailRow>
      )}

      {(model.minAppVersion || model.sdkVersion) && (
        <RailRow label={t("plugins.hub.compatibility")}>
          <span className={RAIL_VALUE}>
            {model.minAppVersion && (
              <span className="block">
                {t("plugins.hub.minAppShort", { version: model.minAppVersion })}
              </span>
            )}
            {model.sdkVersion && (
              <span className="block">
                {t("plugins.hub.sdkVersion")} {model.sdkVersion}
              </span>
            )}
          </span>
        </RailRow>
      )}

      {model.downloads != null && (
        <RailRow label={t("plugins.hub.downloadsLabel")}>
          <span className={RAIL_VALUE}>
            {t("plugins.hub.downloadsShort", { n: formatInstallCount(model.downloads) })}
          </span>
        </RailRow>
      )}

      {model.updatedAt && (
        <RailRow label={t("plugins.hub.updatedAt")}>
          <span className={RAIL_VALUE}>{model.updatedAt.toLocaleDateString(i18n.language)}</span>
        </RailRow>
      )}

      <RailRow label={t("plugins.hub.permissionsTitle")}>
        <PermissionList key={model.id} permissions={model.permissions} />
      </RailRow>

      {model.repo && <RepositoryLinks repo={model.repo} />}
    </aside>
  );
}
