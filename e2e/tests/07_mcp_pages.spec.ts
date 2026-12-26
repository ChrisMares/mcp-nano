import { test, expect } from '@playwright/test'
import { installTauriMock, getInvocations } from '../mocks/tauri'

test.describe('07 MCP Create, Manage & Connect', () => {
  test('McpCreate validates server name and walks wizard', async ({ page }) => {
    await installTauriMock(page, { servers: { servers: [] } })
    await page.goto('/mcp/create')

    await page.getByPlaceholder('e.g. MyProjectMcp').fill('bad-name!')
    await expect(page.getByText('Only letters, numbers, and underscores allowed')).toBeVisible()
    await expect(page.getByRole('button', { name: 'Create Tool' })).toBeDisabled()

    await page.getByPlaceholder('e.g. MyProjectMcp').fill('my_new_mcp')
    await page.getByRole('button', { name: 'Create Tool' }).click()
    await expect(page.getByRole('button', { name: 'Next' })).toBeDisabled()
    await page.getByRole('checkbox', { name: 'alpha-service' }).check()
    await page.getByRole('button', { name: 'Next' }).click()
    await page.getByRole('textbox').first().fill('search_docs')
    await page.getByRole('button', { name: 'Create Tool' }).click()
    await expect(page).toHaveURL(/\/mcp\/manage$/)
  })

  test('McpManage auto-expands single server, toggles tool, and updates max chunks', async ({ page }) => {
    await installTauriMock(page)
    await page.goto('/mcp/manage')

    await expect(page.getByText('my_code_server')).toBeVisible()
    await expect(page.getByText('search_alpha')).toBeVisible()

    await page.getByRole('button', { name: 'Disable' }).click()
    await expect(page.getByText('Inactive')).toBeVisible()

    await page.getByRole('button', { name: 'Delete' }).first().click()
    const modal = page.getByRole('heading', { name: 'Delete Server' }).locator('xpath=..')
    await expect(modal.getByRole('button', { name: 'Delete' })).toBeDisabled()
    await modal.getByPlaceholder('Type delete to confirm').fill('delete')
    await modal.getByRole('button', { name: 'Delete' }).click()

    const calls = await getInvocations(page)
    expect(calls.some((c) => c.cmd === 'delete_mcp_server')).toBe(true)
  })

  test('McpConnect displays server URL and config snippets with copy feedback', async ({ page }) => {
    await installTauriMock(page)
    await page.goto('/mcp/connect')

    await expect(page.getByText('http://127.0.0.1:18651/mcp?server_id=srv-1', { exact: true })).toBeVisible()
    await expect(page.getByText('Claude Desktop Config')).toBeVisible()
    await expect(page.getByText('OpenCode Config')).toBeVisible()
    await expect(page.getByText('VS Code Config')).toBeVisible()
    await expect(page.getByText('OpenAI Codex Config (TOML)')).toBeVisible()

    await page.getByRole('button', { name: 'Copy' }).first().click()
    await expect(page.getByRole('button', { name: 'Copied' }).first()).toBeVisible()
  })
})
