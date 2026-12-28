import { describe, expect, it, vi } from 'vitest'
import { fireEvent, render, screen, within } from '@testing-library/react'
import ToolSourcesSummary from '@/components/mcp/ToolSourcesSummary'
import type { ToolDefinition } from '@/types/mcp'

const makeTool = (overrides: Partial<ToolDefinition> = {}): ToolDefinition => ({
  id: 'tool-1',
  mcp_server_id: 'server-1',
  name: 'search_all',
  description: null,
  active: true,
  created_at: null,
  updated_at: null,
  max_chunk_limit: 5,
  code_search_scopes: [],
  document_search_scopes: [],
  ...overrides,
})

describe('ToolSourcesSummary', () => {
  it('shows a single selected source name', () => {
    const tool = makeTool({
      code_search_scopes: [
        {
          id: 'scope-1',
          tool_definition_id: 'tool-1',
          collection: 'codebase',
          repo_names: ['llama.cpp-main'],
        },
      ],
    })

    render(<ToolSourcesSummary tool={tool} />)

    expect(screen.getByRole('button', { name: 'Data sources: llama.cpp-main' })).toHaveTextContent(
      'llama.cpp-main',
    )
  })

  it('summarizes multiple sources and shows full hover details by category', () => {
    const tool = makeTool({
      code_search_scopes: [
        {
          id: 'scope-1',
          tool_definition_id: 'tool-1',
          collection: 'codebase',
          repo_names: ['llama.cpp-main', 'mcp-nano'],
        },
      ],
      document_search_scopes: [
        {
          id: 'scope-2',
          tool_definition_id: 'tool-1',
          collection: 'general',
          group_ids: ['handbook', 'docs.example.com'],
        },
      ],
    })

    render(
      <ToolSourcesSummary
        tool={tool}
        groupOptions={['handbook']}
        websiteOptions={['docs.example.com']}
      />,
    )

    const trigger = screen.getByRole('button', { name: 'Data sources: llama.cpp-main +3' })
    expect(trigger).toHaveTextContent('llama.cpp-main +3')

    fireEvent.mouseEnter(trigger)

    const tooltip = screen.getByRole('tooltip')
    expect(within(tooltip).getByText('Code')).toBeInTheDocument()
    expect(within(tooltip).getByText('llama.cpp-main')).toBeInTheDocument()
    expect(within(tooltip).getByText('mcp-nano')).toBeInTheDocument()
    expect(within(tooltip).getByText('Documentation')).toBeInTheDocument()
    expect(within(tooltip).getByText('handbook')).toBeInTheDocument()
    expect(within(tooltip).getByText('Websites')).toBeInTheDocument()
    expect(within(tooltip).getByText('docs.example.com')).toBeInTheDocument()

    fireEvent.mouseLeave(trigger)
    expect(screen.queryByRole('tooltip')).toBeNull()
  })

  it('shows an alert icon and tooltip when no sources are selected', () => {
    render(<ToolSourcesSummary tool={makeTool()} />)

    const trigger = screen.getByRole('button', { name: 'No data sources selected' })
    expect(trigger).toHaveTextContent('No data sources')
    expect(trigger.querySelector('svg')).not.toBeNull()

    fireEvent.mouseEnter(trigger)
    expect(screen.getByRole('tooltip')).toHaveTextContent(
      'No code repositories, documentation groups, or websites are selected for this tool.',
    )
  })

  it('keeps sources with the same name in separate categories', () => {
    const tool = makeTool({
      code_search_scopes: [
        {
          id: 'scope-1',
          tool_definition_id: 'tool-1',
          collection: 'codebase',
          repo_names: ['shared'],
        },
      ],
      document_search_scopes: [
        {
          id: 'scope-2',
          tool_definition_id: 'tool-1',
          collection: 'general',
          group_ids: ['shared'],
        },
      ],
    })

    render(<ToolSourcesSummary tool={tool} />)
    const trigger = screen.getByRole('button', { name: 'Data sources: shared +1' })
    fireEvent.mouseEnter(trigger)

    const tooltip = screen.getByRole('tooltip')
    expect(within(tooltip).getByText('Code')).toBeInTheDocument()
    expect(within(tooltip).getByText('Documentation')).toBeInTheDocument()
    expect(within(tooltip).getAllByText('shared')).toHaveLength(2)
  })

  it('flips and clamps the tooltip inside the vertical viewport', () => {
    const tool = makeTool({
      code_search_scopes: [
        {
          id: 'scope-1',
          tool_definition_id: 'tool-1',
          collection: 'codebase',
          repo_names: ['shared'],
        },
      ],
    })
    render(<ToolSourcesSummary tool={tool} />)

    const trigger = screen.getByRole('button', { name: 'Data sources: shared' })
    const viewportHeight = window.innerHeight
    const triggerRect = {
      x: 40,
      y: viewportHeight - 40,
      top: viewportHeight - 40,
      left: 40,
      right: 160,
      bottom: viewportHeight - 20,
      width: 120,
      height: 20,
      toJSON: () => ({}),
    } as DOMRect
    let tooltipHeight = 100
    const emptyRect = {
      x: 0,
      y: 0,
      top: 0,
      left: 0,
      right: 0,
      bottom: 0,
      width: 0,
      height: 0,
      toJSON: () => ({}),
    } as DOMRect
    const spy = vi
      .spyOn(HTMLElement.prototype, 'getBoundingClientRect')
      .mockImplementation(function (this: HTMLElement) {
        if (this.getAttribute('role') === 'tooltip') {
          return {
            ...emptyRect,
            right: 280,
            bottom: tooltipHeight,
            width: 280,
            height: tooltipHeight,
          } as DOMRect
        }
        return this === trigger ? triggerRect : emptyRect
      })

    try {
      fireEvent.mouseEnter(trigger)
      const tooltip = screen.getByRole('tooltip')
      expect(tooltip).toHaveClass('pointer-events-none')
      expect(parseFloat(tooltip.style.top)).toBe(viewportHeight - 40 - 6 - 100)

      fireEvent.mouseLeave(trigger)
      tooltipHeight = viewportHeight + 100
      fireEvent.mouseEnter(trigger)
      expect(parseFloat(screen.getByRole('tooltip').style.top)).toBe(8)
    } finally {
      spy.mockRestore()
    }
  })
})
