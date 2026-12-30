import type { MarketPlugin, PluginInfo } from "@/lib/ipc";
import { categorizePlugin, githubLoginFor, indexUpdatedAt } from "./catalog";

/** Every identity/metadata field the header and rail share, resolved once so
 *  the market entry and the installed record can't disagree mid-render. */
export function pluginDetailModel(
  id: string,
  entry: MarketPlugin | undefined,
  installed: PluginInfo | undefined,
) {
  const name = entry?.name ?? installed?.name ?? id;
  const author = entry?.author || installed?.author || "";
  const repo = entry?.repo;
  return {
    id,
    name,
    description: installed?.description || entry?.description || "",
    author,
    authorLogin: githubLoginFor({ author, repo }),
    version: installed?.version || entry?.version || "",
    tier: installed?.tier ?? entry?.tier,
    repo,
    permissions: installed?.permissions.length
      ? installed.permissions
      : (entry?.permissions ?? []),
    downloads: entry?.downloads ?? null,
    updatedAt: indexUpdatedAt(entry?.updatedAt),
    minAppVersion: entry?.minAppVersion ?? installed?.minAppVersion ?? null,
    sdkVersion: entry?.sdkVersion ?? null,
    category: entry ? categorizePlugin(entry) : null,
  };
}

export type PluginDetailModel = ReturnType<typeof pluginDetailModel>;
