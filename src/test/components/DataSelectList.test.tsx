import { describe, it, expect, vi } from 'vitest'
import { render, screen } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import DataSelectList from '@/components/mcp/DataSelectList'

const baseProps = {
  title: 'Add Code Repos',
  options: ['repo-alpha', 'repo-beta', 'repo-gamma'],
  selected: new Set<string>(),
  onToggle: vi.fn(),
  onSetSelected: vi.fn(),
}

const getSelectAllCheckbox = () => screen.getAllByRole('checkbox')[0] as HTMLInputElement

describe('DataSelectList', () => {
  it('renders nothing when there are no options', () => {
    const { container } = render(<DataSelectList {...baseProps} options={[]} />)
    expect(container.innerHTML).toBe('')
  })

  it('filters options case-insensitively and handles empty search matches', async () => {
    const user = userEvent.setup()
    render(<DataSelectList {...baseProps} selected={new Set(['repo-alpha', 'repo-gamma'])} />)

    await user.type(screen.getByPlaceholderText('Search…'), 'ALPHA')
    expect(screen.getByText('repo-alpha')).toBeInTheDocument()
    expect(screen.queryByText('repo-beta')).not.toBeInTheDocument()
    expect(screen.getByText('1/1')).toBeInTheDocument()
    expect(getSelectAllCheckbox().checked).toBe(true)

    await user.clear(screen.getByPlaceholderText('Search…'))
    await user.type(screen.getByPlaceholderText('Search…'), 'zzz')
    expect(screen.getByText('No matches')).toBeInTheDocument()
  })

  it('toggles an individual option', async () => {
    const onToggle = vi.fn()
    const user = userEvent.setup()
    render(<DataSelectList {...baseProps} onToggle={onToggle} />)

    await user.click(screen.getByText('repo-beta'))
    expect(onToggle).toHaveBeenCalledWith('repo-beta')
  })

  it('select-all and deselect-all only affect currently filtered items', async () => {
    const onSetSelected = vi.fn()
    const user = userEvent.setup()
    const { rerender } = render(
      <DataSelectList
        {...baseProps}
        selected={new Set(['repo-gamma'])}
        onSetSelected={onSetSelected}
      />,
    )

    await user.type(screen.getByPlaceholderText('Search…'), 'alpha')
    await user.click(getSelectAllCheckbox())
    expect(onSetSelected).toHaveBeenLastCalledWith(new Set(['repo-gamma', 'repo-alpha']))

    rerender(
      <DataSelectList
        {...baseProps}
        selected={new Set(['repo-gamma', 'repo-alpha'])}
        onSetSelected={onSetSelected}
      />,
    )
    await user.click(getSelectAllCheckbox())
    expect(onSetSelected).toHaveBeenLastCalledWith(new Set(['repo-gamma']))
  })
})
