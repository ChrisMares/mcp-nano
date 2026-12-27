import React, { useState, useMemo, useCallback } from "react";
import { Globe, RefreshCw, AlertTriangle, Loader2, ChevronDown, ChevronRight, ChevronsDownUp, ChevronsUpDown } from "lucide-react";
import { btnPrimary, btnSecondary } from "@/styles/classes";
import type { UrlTreeNode } from "@/types/embed";
import PathTreeList from "@/components/uploadfiles/PathTreeList";

interface ParsedUrlEntry {
  url: string;
  parsed: URL;
}

interface UrlGroup {
  hostname: string;
  isBaseDomain: boolean;
  urls: string[];
}

interface ParsedUrlGroup extends UrlGroup {
  entries: ParsedUrlEntry[];
}

const MAX_PATH_SEGMENTS = 64;

interface Props {
  websiteUrl: string;
  crawledUrls: string[];
  crawlError: boolean;
  embedJobId: string | null;
  onEmbed: (urls: string[]) => void;
  onStartAnother: () => void;
}

function pathDepth(pathname: string): number {
  return pathname.replace(/\/$/, "").split("/").filter(Boolean).length;
}

function sortUrlEntries(entries: ParsedUrlEntry[]): ParsedUrlEntry[] {
  return [...entries].sort((a, b) => {
    const da = pathDepth(a.parsed.pathname);
    const db = pathDepth(b.parsed.pathname);
    if (da !== db) return da - db;
    return a.url.localeCompare(b.url);
  });
}

function parseUrl(raw: string): URL {
  const trimmed = raw.trim();
  return new URL(/^[a-z][a-z0-9+.-]*:\/\//i.test(trimmed) ? trimmed : `https://${trimmed}`);
}

function tryParseUrl(raw: string): URL | null {
  try {
    return parseUrl(raw);
  } catch {
    return null;
  }
}

function buildUrlGroups(entries: ParsedUrlEntry[], baseUrl: string): ParsedUrlGroup[] {
  if (entries.length === 0) return [];
  const baseHostname = tryParseUrl(baseUrl)?.hostname ?? entries[0].parsed.hostname;

  const groups = new Map<string, ParsedUrlEntry[]>();
  for (const entry of entries) {
    const { hostname } = entry.parsed;
    if (!groups.has(hostname)) groups.set(hostname, []);
    groups.get(hostname)!.push(entry);
  }

  const toGroup = (hostname: string, isBaseDomain: boolean): ParsedUrlGroup => {
    const sorted = sortUrlEntries(groups.get(hostname) ?? []);
    return {
      hostname,
      isBaseDomain,
      entries: sorted,
      urls: sorted.map((entry) => entry.url),
    };
  };

  const result: ParsedUrlGroup[] = [];
  if (groups.has(baseHostname)) {
    result.push(toGroup(baseHostname, true));
    groups.delete(baseHostname);
  }
  for (const hostname of [...groups.keys()].sort()) {
    result.push(toGroup(hostname, false));
  }
  return result;
}

function buildPathTree(entries: ParsedUrlEntry[]): UrlTreeNode[] {
  const root: UrlTreeNode = { segment: "", fullPath: "", depth: 0, children: [], url: null };

  for (const { url, parsed } of entries) {
    const origin = parsed.origin;
    const pathname = parsed.pathname.replace(/\/$/, "") || "/";
    const segments = pathname === "/" ? [] : pathname.slice(1).split("/");
    const capped = segments.length > MAX_PATH_SEGMENTS
      ? [...segments.slice(0, MAX_PATH_SEGMENTS - 1), segments.slice(MAX_PATH_SEGMENTS - 1).join("/")]
      : segments;

    let node = root;
    for (let i = 0; i < capped.length; i++) {
      let child = node.children.find((c) => c.segment === capped[i]);
      if (!child) {
        const childPath = "/" + capped.slice(0, i + 1).join("/");
        child = {
          segment: capped[i],
          fullPath: `${origin}${childPath}`,
          depth: node.depth + 1,
          children: [],
          url: null,
        };
        node.children.push(child);
      }
      node = child;
    }
    node.url = url;
  }

  return root.children;
}

function collectBranchData(
  nodes: UrlTreeNode[],
  branchLeaves: Map<string, string[]>,
  allBranchPaths: string[],
  defaultCollapsedPaths: string[],
): string[] {
  const leaves: string[] = [];
  for (const node of nodes) {
    if (node.children.length > 0) {
      allBranchPaths.push(node.fullPath);
      if (node.depth >= 2) defaultCollapsedPaths.push(node.fullPath);
      const childLeaves = collectBranchData(
        node.children,
        branchLeaves,
        allBranchPaths,
        defaultCollapsedPaths,
      );
      branchLeaves.set(node.fullPath, childLeaves);
      if (node.url) leaves.push(node.url);
      for (const leaf of childLeaves) leaves.push(leaf);
    } else if (node.url) {
      leaves.push(node.url);
    }
  }
  return leaves;
}

const WebsiteProcessingStep: React.FC<Props> = ({
  websiteUrl, crawledUrls, crawlError, embedJobId,
  onEmbed, onStartAnother,
}) => {
  const parsedUrls = useMemo(
    () =>
      crawledUrls.flatMap((url) => {
        const parsed = tryParseUrl(url);
        return parsed ? [{ url, parsed }] : [];
      }),
    [crawledUrls],
  );
  const validUrls = useMemo(() => parsedUrls.map((entry) => entry.url), [parsedUrls]);

  const { urlGroups, pathTrees, branchLeaves, allBranchPaths, defaultCollapsedPaths } = useMemo(() => {
    const groups = buildUrlGroups(parsedUrls, websiteUrl);
    const treeMap = new Map<string, UrlTreeNode[]>();
    const leafMap = new Map<string, string[]>();
    const branchPaths: string[] = [];
    const defaultCollapsed: string[] = [];

    for (const group of groups) {
      const tree = buildPathTree(group.entries);
      treeMap.set(group.hostname, tree);
      collectBranchData(tree, leafMap, branchPaths, defaultCollapsed);
    }

    return {
      urlGroups: groups.map(({ hostname, isBaseDomain, urls }) => ({ hostname, isBaseDomain, urls })),
      pathTrees: treeMap,
      branchLeaves: leafMap,
      allBranchPaths: branchPaths,
      defaultCollapsedPaths: defaultCollapsed,
    };
  }, [parsedUrls, websiteUrl]);

  const initialCollapsedHosts = useMemo(() => {
    if (urlGroups.length === 0) return new Set<string>();
    const base = urlGroups[0].hostname;
    return new Set(urlGroups.filter((group) => group.hostname !== base).map((group) => group.hostname));
  }, [urlGroups]);

  const [checked, setChecked] = useState<Set<string>>(() => new Set(validUrls));
  const [collapsedHosts, setCollapsedHosts] = useState<Set<string>>(() => new Set(initialCollapsedHosts));
  const [collapsedPaths, setCollapsedPaths] = useState<Set<string>>(() => new Set(defaultCollapsedPaths));
  const [prevInput, setPrevInput] = useState({ crawledUrls, websiteUrl });

  if (prevInput.crawledUrls !== crawledUrls || prevInput.websiteUrl !== websiteUrl) {
    setPrevInput({ crawledUrls, websiteUrl });
    setChecked(new Set(validUrls));
    setCollapsedHosts(new Set(initialCollapsedHosts));
    setCollapsedPaths(new Set(defaultCollapsedPaths));
  }

  const totalChecked = checked.size;

  const toggleUrl = useCallback((url: string) => {
    setChecked(prev => {
      const next = new Set(prev);
      if (next.has(url)) next.delete(url); else next.add(url);
      return next;
    });
  }, []);

  const toggleUrlSet = useCallback((urls: string[]) => {
    setChecked(prev => {
      const allChecked = urls.every(u => prev.has(u));
      const next = new Set(prev);
      for (const url of urls) {
        if (allChecked) next.delete(url); else next.add(url);
      }
      return next;
    });
  }, []);

  const toggleAll = useCallback(() => {
    setChecked(prev => (prev.size === validUrls.length ? new Set() : new Set(validUrls)));
  }, [validUrls]);

  const toggleHostCollapse = useCallback((hostname: string) => {
    setCollapsedHosts(prev => {
      const next = new Set(prev);
      if (next.has(hostname)) next.delete(hostname);
      else next.add(hostname);
      return next;
    });
  }, []);

  const togglePathCollapse = useCallback((path: string) => {
    setCollapsedPaths(prev => {
      const next = new Set(prev);
      if (next.has(path)) next.delete(path);
      else next.add(path);
      return next;
    });
  }, []);

  const expandAllPaths = useCallback(() => setCollapsedPaths(new Set()), []);
  const collapseAllPaths = useCallback(() => setCollapsedPaths(new Set(allBranchPaths)), [allBranchPaths]);

  if (!embedJobId) {
    return (
      <div>
        <div className="flex items-center gap-3 mb-4">
          <div className="p-2 rounded-lg bg-primary/15">
            <Globe size={22} className="text-primary" />
          </div>
          <h2 className="text-lg font-semibold text-foreground">Review Crawl Results</h2>
        </div>

        {crawlError && (
          <div className="flex items-start gap-2 mb-4 px-3 py-2.5 rounded-lg bg-warning/10 border border-warning/40 text-sm text-warning">
            <AlertTriangle size={16} className="shrink-0 mt-0.5" />
            <span>Crawl failed. Please check the URL and try again.</span>
          </div>
        )}

        {crawledUrls.length === 0 && !crawlError && (
          <div className="flex flex-col items-center gap-3 py-8 text-muted-foreground">
            <Loader2 size={28} className="animate-spin text-primary" />
            <p className="text-sm">Crawling {websiteUrl}...</p>
          </div>
        )}

        {crawledUrls.length > 0 && validUrls.length === 0 && (
          <div className="flex items-start gap-2 mb-4 px-3 py-2.5 rounded-lg bg-warning/10 border border-warning/40 text-sm text-warning">
            <AlertTriangle size={16} className="shrink-0 mt-0.5" />
            <span>No usable URLs were returned by the crawl.</span>
          </div>
        )}

        {validUrls.length > 0 && (
          <>
            <p className="text-sm text-muted-foreground mb-4">
              Found <span className="font-semibold text-foreground">{validUrls.length}</span> URLs from{" "}
              <span className="font-medium text-foreground break-all">{websiteUrl}</span>.
              Deselect URLs you don't want embedded.
            </p>

            <div className="rounded-lg border border-border bg-muted/30 p-4 mb-4">
              <div className="flex items-center justify-between mb-3">
                <label className="flex items-center gap-2 cursor-pointer select-none">
                  <input
                    type="checkbox"
                    checked={totalChecked === validUrls.length && validUrls.length > 0}
                    onChange={toggleAll}
                    className="w-4 h-4 rounded accent-primary cursor-pointer"
                  />
                  <span className="text-sm font-medium text-foreground">
                    {totalChecked === validUrls.length ? "Deselect all" : "Select all"} ({totalChecked} of {validUrls.length})
                  </span>
                </label>
                <div className="flex gap-1">
                  <button
                    onClick={expandAllPaths}
                    className="px-2 py-1 text-xs rounded border border-border text-muted-foreground hover:text-foreground hover:bg-muted transition-colors flex items-center gap-1"
                  >
                    <ChevronsDownUp size={12} /> Expand All
                  </button>
                  <button
                    onClick={collapseAllPaths}
                    className="px-2 py-1 text-xs rounded border border-border text-muted-foreground hover:text-foreground hover:bg-muted transition-colors flex items-center gap-1"
                  >
                    <ChevronsUpDown size={12} /> Collapse All
                  </button>
                </div>
              </div>

              <div className="space-y-1 border-t border-border pt-2">
                {urlGroups.map((group) => {
                  const groupChecked = group.urls.filter(u => checked.has(u)).length;
                  const allGroupChecked = groupChecked === group.urls.length;
                  const isHostCollapsed = collapsedHosts.has(group.hostname);
                  const tree = pathTrees.get(group.hostname) ?? [];

                  return (
                    <div key={group.hostname}>
                      <div className="flex items-center gap-2 py-1.5 hover:bg-muted/30 rounded px-1">
                        <button
                          onClick={() => toggleHostCollapse(group.hostname)}
                          className="text-muted-foreground hover:text-foreground shrink-0"
                        >
                          {isHostCollapsed ? <ChevronRight size={14} /> : <ChevronDown size={14} />}
                        </button>
                        <input
                          type="checkbox"
                          checked={allGroupChecked}
                          ref={el => { if (el) el.indeterminate = groupChecked > 0 && groupChecked < group.urls.length; }}
                          onChange={() => toggleUrlSet(group.urls)}
                          className="w-4 h-4 rounded accent-primary cursor-pointer shrink-0"
                        />
                        <span className="text-xs font-medium text-foreground truncate">
                          {group.hostname}
                        </span>
                        <span className="text-xs text-muted-foreground ml-auto shrink-0">
                          {groupChecked}/{group.urls.length}
                        </span>
                      </div>

                      {!isHostCollapsed && (
                        <div className="ml-6 space-y-0.5 border-l border-border/50 pl-3">
                          <PathTreeList
                            nodes={tree}
                            checked={checked}
                            collapsedPaths={collapsedPaths}
                            branchLeaves={branchLeaves}
                            onToggleUrl={toggleUrl}
                            onToggleUrlSet={toggleUrlSet}
                            onToggleCollapse={togglePathCollapse}
                          />
                        </div>
                      )}
                    </div>
                  );
                })}
              </div>
            </div>

            <div className="flex gap-3">
              <button onClick={onStartAnother} className={btnSecondary}>
                Cancel
              </button>
              <button
                disabled={totalChecked === 0}
                onClick={() => onEmbed(Array.from(checked))}
                className={btnPrimary}
              >
                Embed {totalChecked} page{totalChecked !== 1 ? "s" : ""}
              </button>
            </div>
          </>
        )}
      </div>
    );
  }

  return (
    <div>
      <div className="flex items-center gap-3 mb-4">
        <div className="p-2 rounded-lg bg-primary/15">
          <Globe size={22} className="text-primary" />
        </div>
        <h2 className="text-lg font-semibold text-foreground">Embedding Website</h2>
      </div>

      <p className="text-sm text-muted-foreground mb-4">
        Embedding {totalChecked} page{totalChecked !== 1 && "s"}. Progress is shown below.
      </p>

      <button onClick={onStartAnother} className={btnPrimary}>
        <RefreshCw size={16} /> Start Another
      </button>
    </div>
  );
};

export default WebsiteProcessingStep;
