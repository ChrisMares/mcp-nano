export interface McpServer {
  id: string;
  name: string;
  description: string | null;
  active: boolean;
  created_at: string | null;
  updated_at: string | null;
  tools?: ToolDefinition[];
}

export interface ToolDefinition {
  id: string;
  mcp_server_id: string;
  name: string;
  description: string | null;
  active: boolean;
  created_at: string | null;
  updated_at: string | null;
  max_chunk_limit: number | null;
  code_search_scopes: ToolCodeSearchScope[];
  document_search_scopes: ToolDocumentSearchScope[];
}

export interface ToolCodeSearchScope {
  id: string;
  tool_definition_id: string;
  collection: string;
  repo_names: string[];
}

export interface ToolDocumentSearchScope {
  id: string;
  tool_definition_id: string;
  collection: string;
  group_ids: string[];
}

/** Mirrors the Rust `ToolPayload` request struct. */
export interface ToolPayload {
  name: string;
  description: string;
  code_search_scopes: { collection: string; repo_names: string[] }[];
  document_search_scopes: { collection: string; group_ids: string[] }[];
  max_chunk_limit: number;
}

export interface ToolFormData {
  name: string;
  description: string;
  selectedRepos: Set<string>;
  selectedGroups: Set<string>;
  selectedWebsites: Set<string>;
  maxChunkLimit: number;
}

export const DEFAULT_MAX_CHUNK_LIMIT = 5;

export const emptyToolForm = (): ToolFormData => ({
  name: "",
  description: "",
  selectedRepos: new Set(),
  selectedGroups: new Set(),
  selectedWebsites: new Set(),
  maxChunkLimit: DEFAULT_MAX_CHUNK_LIMIT,
});

export const toolFormToPayload = (form: ToolFormData): ToolPayload => {
  const groupIds = new Set(form.selectedGroups);
  form.selectedWebsites.forEach((w) => groupIds.add(w));
  return {
    name: form.name.trim(),
    description: form.description.trim(),
    code_search_scopes:
      form.selectedRepos.size > 0
        ? [{ collection: "codebase", repo_names: Array.from(form.selectedRepos) }]
        : [],
    document_search_scopes:
      groupIds.size > 0
        ? [{ collection: "general", group_ids: Array.from(groupIds) }]
        : [],
    max_chunk_limit: form.maxChunkLimit,
  };
};

export const toolToFormData = (
  tool: ToolDefinition,
  knownWebsiteGroups: string[] = [],
  knownDocumentGroups?: string[],
): ToolFormData => {
  const repos = new Set<string>();
  tool.code_search_scopes.forEach((s) => s.repo_names.forEach((r) => repos.add(r)));
  const groups = new Set<string>();
  const websites = new Set<string>();
  const websiteSet = new Set(knownWebsiteGroups);
  const documentSet = knownDocumentGroups ? new Set(knownDocumentGroups) : null;
  tool.document_search_scopes.forEach((s) => s.group_ids.forEach((g) => {
    const isWebsite = websiteSet.has(g);
    const isDocument = documentSet ? documentSet.has(g) || !isWebsite : !isWebsite;
    if (isWebsite) websites.add(g);
    if (isDocument) groups.add(g);
  }));
  return {
    name: tool.name,
    description: tool.description || "",
    selectedRepos: repos,
    selectedGroups: groups,
    selectedWebsites: websites,
    maxChunkLimit: tool.max_chunk_limit ?? DEFAULT_MAX_CHUNK_LIMIT,
  };
};

export interface ConnectionInfo {
  mcp_url: string;
  server_id: string;
  server_name: string;
  full_url: string;
  /** JSON config objects for each client, except `codex` which is TOML text. */
  config_snippets: {
    claude_desktop: Record<string, unknown>;
    opencode: Record<string, unknown>;
    vscode: Record<string, unknown>;
    codex: string;
  };
}
