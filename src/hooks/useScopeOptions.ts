import { useState, useEffect } from "react";
import { getMetadataValues, getWebsites } from "@/utils/apicalls";
import { useBackendStatus } from "@/hooks/use-backend-status";
import { isBackendReady } from "@/lib/utils";
import type { WebsiteItem } from "@/types/embed";

// Fetches available repo names, document group IDs, and website hostnames for scope selection
export function useScopeOptions() {
  const [repoOptions, setRepoOptions] = useState<string[]>([]);
  const [groupOptions, setGroupOptions] = useState<string[]>([]);
  const [websiteOptions, setWebsiteOptions] = useState<string[]>([]);
  const backendStatus = useBackendStatus();
  const backendReady = isBackendReady(backendStatus);

  useEffect(() => {
    if (!backendReady) return;
    let cancelled = false;

    Promise.all([
      getMetadataValues("codebase", "repo_name").catch(() => ({ values: [] as string[] })),
      getMetadataValues("general", "group").catch(() => ({ values: [] as string[] })),
      getWebsites().catch(() => ({ websites: [] as WebsiteItem[] })),
    ]).then(([reposRes, groupsRes, websitesRes]) => {
      if (cancelled) return;
      setRepoOptions([...(reposRes.values ?? [])].sort());
      const allGroups = [...(groupsRes.values ?? [])].sort();
      const websiteHostnames = [
        ...new Set(
          (websitesRes.websites ?? [])
            .map((website) => website.group)
            .filter((group): group is string => Boolean(group)),
        ),
      ].sort();
      setWebsiteOptions(websiteHostnames);
      setGroupOptions(allGroups.filter((g) => !websiteHostnames.includes(g)));
    });

    return () => {
      cancelled = true;
    };
  }, [backendReady]);

  return { repoOptions, groupOptions, websiteOptions };
}
