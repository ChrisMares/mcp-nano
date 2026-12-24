import { describe, it, expect } from 'vitest'
import {
  emptyToolForm,
  toolFormToPayload,
  toolToFormData,
  type ToolDefinition,
} from '@/types/mcp'

describe('mcp tool form serialization', () => {
  it('trims fields and builds code and document scopes from selections', () => {
    const form = emptyToolForm()
    form.name = '  my_tool  '
    form.description = ' desc '
    form.selectedRepos = new Set(['repo-1', 'repo-2'])
    form.selectedGroups = new Set(['group-1'])

    const payload = toolFormToPayload(form)
    expect(payload.name).toBe('my_tool')
    expect(payload.description).toBe('desc')
    expect(payload.code_search_scopes).toEqual([
      { collection: 'codebase', repo_names: ['repo-1', 'repo-2'] },
    ])
    expect(payload.document_search_scopes).toEqual([
      { collection: 'general', group_ids: ['group-1'] },
    ])
  })

  it('merges and deduplicates selected websites into document group_ids', () => {
    const form = emptyToolForm()
    form.name = 'web_tool'
    form.selectedGroups = new Set(['docs.example.com', 'notes'])
    form.selectedWebsites = new Set(['docs.example.com', 'blog.example.com'])

    const payload = toolFormToPayload(form)
    expect(payload.document_search_scopes).toEqual([
      {
        collection: 'general',
        group_ids: ['docs.example.com', 'notes', 'blog.example.com'],
      },
    ])
  })

  it('round-trips a ToolDefinition back into form state, splitting websites from groups', () => {
    const tool: ToolDefinition = {
      id: 't1',
      mcp_server_id: 's1',
      name: 'mixed_tool',
      description: null,
      active: true,
      created_at: '',
      updated_at: '',
      max_chunk_limit: null,
      code_search_scopes: [
        { id: 'cs1', tool_definition_id: 't1', collection: 'codebase', repo_names: ['repo-a'] },
      ],
      document_search_scopes: [
        {
          id: 'ds1',
          tool_definition_id: 't1',
          collection: 'general',
          group_ids: ['doc-group', 'docs.example.com'],
        },
      ],
    }

    const form = toolToFormData(tool, ['docs.example.com'])
    expect(form.name).toBe('mixed_tool')
    expect(form.description).toBe('')
    expect(form.selectedRepos).toEqual(new Set(['repo-a']))
    expect(form.selectedGroups).toEqual(new Set(['doc-group']))
    expect(form.selectedWebsites).toEqual(new Set(['docs.example.com']))
  })
})
