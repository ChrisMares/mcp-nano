import { describe, it, expect, vi } from 'vitest'
import { screen } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import ToolWizard from '@/components/mcp/ToolWizard'
import { renderWithProviders } from '../helpers'

describe('ToolWizard', () => {
  const baseProps = {
    repoOptions: ['repo-1'],
    groupOptions: ['group-1'],
    websiteOptions: ['docs.example.com'],
    onSave: vi.fn(),
    saving: false,
    saveLabel: 'Create Tool',
    onCancel: vi.fn(),
  }

  it('walks through selecting code and docs, validates tool name, and saves', async () => {
    const user = userEvent.setup()
    const onSave = vi.fn()
    renderWithProviders(<ToolWizard {...baseProps} onSave={onSave} />)

    const next = screen.getByRole('button', { name: 'Next' })
    expect(next).toBeDisabled()

    await user.click(screen.getByText('repo-1'))
    await user.click(screen.getByText('group-1'))
    await user.click(screen.getByText('docs.example.com'))
    expect(next).toBeEnabled()

    await user.click(next)

    const nameInput = screen.getByPlaceholderText('e.g. search_backend_code')
    const saveBtn = screen.getByRole('button', { name: 'Create Tool' })
    expect(saveBtn).toBeDisabled()

    await user.type(nameInput, 'bad-name')
    expect(saveBtn).toBeDisabled()

    await user.clear(nameInput)
    await user.type(nameInput, 'search all')
    expect(nameInput).toHaveValue('searchall')
    expect(saveBtn).toBeEnabled()

    await user.click(saveBtn)
    expect(onSave).toHaveBeenCalledWith(
      expect.objectContaining({
        name: 'searchall',
        selectedRepos: new Set(['repo-1']),
        selectedGroups: new Set(['group-1']),
        selectedWebsites: new Set(['docs.example.com']),
      }),
    )
  })

  it('pre-populates existing data in edit mode and supports delete and cancel', async () => {
    const user = userEvent.setup()
    const onCancel = vi.fn()
    const onDelete = vi.fn()
    renderWithProviders(
      <ToolWizard
        {...baseProps}
        editMode
        saveLabel="Save Changes"
        onCancel={onCancel}
        onDelete={onDelete}
        initialData={{
          name: 'existing_tool',
          description: 'desc',
          selectedRepos: new Set(['repo-1']),
          selectedGroups: new Set(),
          selectedWebsites: new Set(),
          maxChunkLimit: 5,
        }}
      />,
    )

    expect(screen.getByDisplayValue('existing_tool')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Save Changes' })).toBeEnabled()

    await user.click(screen.getByRole('button', { name: 'Delete Tool' }))
    expect(onDelete).toHaveBeenCalledOnce()

    await user.click(screen.getByRole('button', { name: 'Cancel' }))
    expect(onCancel).toHaveBeenCalledOnce()
  })
})
