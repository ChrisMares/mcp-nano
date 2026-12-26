import type { Page } from '@playwright/test'

export interface MockTauriOptions {
  theme?: 'light' | 'dark'
  backendStatus?: Record<string, unknown>
  files?: { repos: unknown[]; documents: unknown[] }
  websites?: { websites: unknown[] }
  servers?: { servers: unknown[] }
  activeJobs?: { jobs: unknown[]; total_count: number }
  metadataValues?: Record<string, string[]>
  dialogPaths?: string[] | null
  connectionInfo?: Record<string, unknown>
  ragResponse?: Record<string, unknown>
  crawlUrls?: string[]
  failCommands?: Record<string, string>
  uploadOverrides?: Record<string, { message: string; jobs: unknown[]; errors: string[] }>
}

export const defaultBackendStatus = {
  qdrant_ready: true,
  qdrant_error: null,
  http_port: 18633,
  grpc_port: 18634,
  db_ready: true,
  embedders_ready: true,
  embedding_device: 'CUDA (GPU)',
  model_statuses: [
    { role: 'Dense', model: 'snowflake-arctic-embed-xs', device: 'CUDA (GPU)', cpu_reason: null },
    { role: 'Reranker', model: 'ms-marco-MiniLM-L6-v2', device: 'CUDA (GPU)', cpu_reason: null },
  ],
  qdrant_storage_path: '/home/user/.local/share/mcp-nano/qdrant',
  sqlite_path: '/home/user/.local/share/mcp-nano/app.db',
  logs_path: '/home/user/.local/share/mcp-nano/logs',
  logs_size_bytes: 24576,
  worker_ready: true,
}

export const sampleFiles = {
  repos: [
    { repo_name: 'alpha-service', created_at: '2026-10-15T12:00:00Z', storage_object_id: 'repo-1' },
    { repo_name: 'beta-web', created_at: '2026-11-02T09:30:00Z', storage_object_id: 'repo-2' },
  ],
  documents: [
    {
      filename: '11111111-2222-3333-4444-555555555555_architecture.pdf',
      group: 'default',
      file_type: 'application/pdf',
      size_bytes: 1048576,
      created_at: '2026-10-20T10:00:00Z',
      storage_object_id: 'doc-1',
    },
    {
      filename: 'roadmap.md',
      group: 'product',
      file_type: 'text/markdown',
      size_bytes: 8192,
      created_at: '2026-11-10T15:00:00Z',
      storage_object_id: 'doc-2',
    },
  ],
}

export const sampleWebsites = {
  websites: [
    {
      url: 'https://docs.example.com/guide/intro',
      group: 'docs.example.com',
      chunk_count: 14,
      embedded_at: '2026-11-20T08:00:00Z',
    },
    {
      url: 'https://docs.example.com/guide/api',
      group: 'docs.example.com',
      chunk_count: 22,
      embedded_at: '2026-11-20T08:01:00Z',
    },
  ],
}

export const sampleServers = {
  servers: [
    {
      id: 'srv-1',
      name: 'my_code_server',
      description: 'Local workspace search',
      active: true,
      created_at: '2026-10-01T00:00:00Z',
      updated_at: '2026-11-01T00:00:00Z',
      tools: [
        {
          id: 'tool-1',
          name: 'search_alpha',
          description: 'Search alpha-service codebase',
          active: true,
          max_chunk_limit: 10,
          code_search_scopes: [{ collection: 'codebase', repo_names: ['alpha-service'] }],
          document_search_scopes: [],
        },
      ],
    },
  ],
}

export const sampleConnectionInfo = {
  server_id: 'srv-1',
  server_name: 'my_code_server',
  full_url: 'http://127.0.0.1:18651/mcp?server_id=srv-1',
  port: 18651,
  config_snippets: {
    claude_desktop: {
      mcpServers: {
        my_code_server: { url: 'http://127.0.0.1:18651/mcp?server_id=srv-1' },
      },
    },
    opencode: {
      mcp: {
        my_code_server: { type: 'remote', url: 'http://127.0.0.1:18651/mcp?server_id=srv-1' },
      },
    },
    vscode: {
      servers: {
        my_code_server: { type: 'http', url: 'http://127.0.0.1:18651/mcp?server_id=srv-1' },
      },
    },
    codex: '[mcp_servers.my_code_server]\nurl = "http://127.0.0.1:18651/mcp?server_id=srv-1"',
  },
}

export const sampleRagResponse = {
  query: 'how does auth work',
  results: [
    {
      score: 0.91,
      content: 'pub fn authenticate(token: &str) -> Result<Session> { Ok(Session) }',
      metadata: {
        node_id: 'alpha-service::src/auth.rs::authenticate',
        repo_name: 'alpha-service',
        path: 'src/auth.rs',
        symbol: 'authenticate',
      },
    },
    {
      score: 0.78,
      content: 'fn verify_signature(bytes: &[u8]) -> bool { true }',
      metadata: {
        repo_name: 'alpha-service',
        path: 'src/crypto.rs',
      },
    },
  ],
  total_results: 2,
}

export async function installTauriMock(page: Page, options: MockTauriOptions = {}) {
  const seed = {
    theme: options.theme ?? 'light',
    backendStatus: options.backendStatus ?? defaultBackendStatus,
    files: options.files ?? sampleFiles,
    websites: options.websites ?? sampleWebsites,
    servers: options.servers ?? sampleServers,
    activeJobs: options.activeJobs ?? { jobs: [], total_count: 0 },
    metadataValues: options.metadataValues ?? {
      'codebase:repo_name': ['alpha-service', 'beta-web'],
      'general:group': ['default', 'product'],
    },
    dialogPaths: options.dialogPaths ?? null,
    connectionInfo: options.connectionInfo ?? sampleConnectionInfo,
    ragResponse: options.ragResponse ?? sampleRagResponse,
    crawlUrls: options.crawlUrls ?? [
      'https://docs.example.com/',
      'https://docs.example.com/guide',
      'https://docs.example.com/guide/install',
    ],
    failCommands: options.failCommands ?? {},
    uploadOverrides: options.uploadOverrides ?? {},
  }

  await page.addInitScript((init) => {
    try {
      window.localStorage.setItem('theme', init.theme)
    } catch {
      // ignore
    }

    const callbacks = new Map<number, (payload: unknown) => void>()
    const listeners = new Map<string, Set<number>>()
    let nextId = 1
    let nextJobSeq = 1
    const invocations: Array<{ cmd: string; args: unknown }> = []

    const state = {
      backendStatus: init.backendStatus,
      files: JSON.parse(JSON.stringify(init.files)),
      websites: JSON.parse(JSON.stringify(init.websites)),
      servers: JSON.parse(JSON.stringify(init.servers)),
      activeJobs: JSON.parse(JSON.stringify(init.activeJobs)),
      metadataValues: init.metadataValues,
      dialogPaths: init.dialogPaths,
      connectionInfo: init.connectionInfo,
      ragResponse: init.ragResponse,
      crawlUrls: init.crawlUrls,
      failCommands: init.failCommands,
      uploadOverrides: init.uploadOverrides,
    }

    const emit = (event: string, payload: unknown) => {
      const ids = listeners.get(event)
      if (!ids) return
      for (const id of Array.from(ids)) {
        const cb = callbacks.get(id)
        if (cb) {
          cb({ event, id, payload })
        }
      }
    }

    const unregisterListener = (event: string, id: number) => {
      listeners.get(event)?.delete(id)
    }

    const runCallback = (id: number, data: unknown) => {
      const cb = callbacks.get(id)
      if (cb) cb(data)
    }

    const transformCallback = (callback?: (payload: unknown) => void, once = false) => {
      const id = nextId++
      callbacks.set(id, (data) => {
        if (once) callbacks.delete(id)
        callback?.(data)
      })
      return id
    }

    const makeUploadResponse = (cmd: string, args: { paths?: string[]; embeddingOptions?: { collection?: string } }) => {
      const override = state.uploadOverrides[cmd]
      if (override) return override
      const paths = args.paths ?? []
      const jobs = paths.map((p) => {
        const name = p.replace(/\\/g, '/').split('/').pop() || p
        return {
          filename: name,
          job_id: `mock-job-${nextJobSeq++}`,
          collection: args.embeddingOptions?.collection ?? 'general',
          status: 'PENDING',
        }
      })
      return {
        message: `Queued ${jobs.length} job(s)`,
        jobs,
        errors: [],
      }
    }

    const invoke = async (cmd: string, args: Record<string, unknown> = {}) => {
      invocations.push({ cmd, args })

      if (cmd === 'plugin:event|listen') {
        const event = args.event as string
        const handlerId = args.handler as number
        if (!listeners.has(event)) listeners.set(event, new Set())
        listeners.get(event)!.add(handlerId)
        return handlerId
      }
      if (cmd === 'plugin:event|unlisten') {
        unregisterListener(args.event as string, args.eventId as number)
        return null
      }
      if (cmd === 'plugin:event|emit') {
        emit(args.event as string, args.payload)
        return null
      }
      if (cmd === 'plugin:dialog|open') {
        return state.dialogPaths
      }

      if (state.failCommands[cmd]) {
        throw state.failCommands[cmd]
      }

      switch (cmd) {
        case 'get_backend_status':
          return state.backendStatus
        case 'get_files':
          return state.files
        case 'get_websites':
          return state.websites
        case 'get_active_jobs':
          return state.activeJobs
        case 'get_metadata_values': {
          const key = `${args.collectionName}:${args.key}`
          return { values: state.metadataValues[key] ?? [] }
        }
        case 'upload_repo_zip':
        case 'upload_documents':
        case 'upload_code_files':
          return makeUploadResponse(cmd, args as { paths?: string[]; embeddingOptions?: { collection?: string } })
        case 'cancel_job':
          return undefined
        case 'delete_repo':
          state.files.repos = state.files.repos.filter((r: { repo_name: string }) => r.repo_name !== args.repoName)
          return { deleted: true }
        case 'delete_document':
          state.files.documents = state.files.documents.filter(
            (d: { storage_object_id: string }) => d.storage_object_id !== args.storageObjectId,
          )
          return { deleted: true }
        case 'delete_group':
          state.files.documents = state.files.documents.filter((d: { group: string }) => d.group !== args.groupName)
          return { deleted: true }
        case 'clear_user_collection':
          if (args.collectionName === 'codebase') state.files.repos = []
          else state.files.documents = []
          return { deleted: true }
        case 'delete_website':
          state.websites.websites = state.websites.websites.filter((w: { url: string }) => w.url !== args.url)
          return { deleted: true }
        case 'delete_website_group':
          state.websites.websites = state.websites.websites.filter(
            (w: { group: string }) => w.group !== args.groupName,
          )
          return { deleted: true }
        case 'clear_websites':
          state.websites.websites = []
          return { deleted: true }
        case 'rag_query':
          return state.ragResponse
        case 'get_mcp_servers':
          return state.servers
        case 'get_mcp_server': {
          const server = state.servers.servers.find((s: { id: string }) => s.id === args.serverId)
          return { server }
        }
        case 'create_mcp_server': {
          const created = {
            id: `srv-${Date.now()}`,
            name: args.name,
            description: args.description ?? null,
            active: true,
            created_at: new Date().toISOString(),
            updated_at: new Date().toISOString(),
            tools: [],
          }
          state.servers.servers.push(created)
          return { server: created }
        }
        case 'delete_mcp_server':
          state.servers.servers = state.servers.servers.filter((s: { id: string }) => s.id !== args.serverId)
          return { message: 'deleted' }
        case 'create_mcp_tool': {
          const server = state.servers.servers.find((s: { id: string }) => s.id === args.serverId)
          const td = args.toolData as Record<string, unknown>
          const tool = { id: `tool-${Date.now()}`, active: true, ...td }
          server?.tools.push(tool)
          return { tool }
        }
        case 'update_mcp_tool': {
          const server = state.servers.servers.find((s: { id: string }) => s.id === args.serverId)
          const idx = server?.tools.findIndex((t: { id: string }) => t.id === args.toolId) ?? -1
          if (server && idx >= 0) {
            server.tools[idx] = { ...server.tools[idx], ...(args.toolData as Record<string, unknown>) }
            return { tool: server.tools[idx] }
          }
          return { tool: null }
        }
        case 'delete_mcp_tool': {
          const server = state.servers.servers.find((s: { id: string }) => s.id === args.serverId)
          if (server) {
            server.tools = server.tools.filter((t: { id: string }) => t.id !== args.toolId)
          }
          return { message: 'deleted' }
        }
        case 'toggle_mcp_tool': {
          const server = state.servers.servers.find((s: { id: string }) => s.id === args.serverId)
          const tool = server?.tools.find((t: { id: string }) => t.id === args.toolId)
          if (tool) tool.active = args.active
          return { tool }
        }
        case 'get_mcp_connection_info':
          return state.connectionInfo
        case 'crawl_website':
          emit('crawl_progress', { url: args.url, phase: 'done', found_count: state.crawlUrls.length })
          return { urls: state.crawlUrls, count: state.crawlUrls.length }
        case 'cancel_website_crawl':
        case 'clear_website_cache':
        case 'open_graph_viewer':
          return undefined
        case 'embed_website':
          return { job_id: `web-job-${nextJobSeq++}`, url_count: (args.urls as string[]).length }
        default:
          return undefined
      }
    }

    const w = window as unknown as Record<string, unknown>
    w.__TAURI_INTERNALS__ = {
      invoke,
      transformCallback,
      unregisterCallback: (id: number) => callbacks.delete(id),
      runCallback,
      callbacks,
      convertFileSrc: (p: string) => p,
      metadata: {
        currentWindow: { label: 'main' },
        currentWebview: { label: 'main' },
      },
    }
    w.__TAURI_EVENT_PLUGIN_INTERNALS__ = {
      unregisterListener,
    }
    w.__MOCK_TAURI__ = {
      emit,
      invocations,
      state,
      setDialogPaths: (paths: string[] | null) => {
        state.dialogPaths = paths
      },
      setFailCommand: (cmd: string, message: string | null) => {
        if (message === null) delete state.failCommands[cmd]
        else state.failCommands[cmd] = message
      },
    }
  }, seed)
}

export async function emitTauriEvent(page: Page, event: string, payload: unknown) {
  await page.evaluate(
    ([ev, data]) => {
      const mock = (window as unknown as { __MOCK_TAURI__: { emit: (e: string, p: unknown) => void } })
        .__MOCK_TAURI__
      mock.emit(ev, data)
    },
    [event, payload] as const,
  )
}

export async function getInvocations(page: Page): Promise<Array<{ cmd: string; args: Record<string, unknown> }>> {
  return page.evaluate(() => {
    const mock = (
      window as unknown as {
        __MOCK_TAURI__: { invocations: Array<{ cmd: string; args: Record<string, unknown> }> }
      }
    ).__MOCK_TAURI__
    return mock.invocations
  })
}
