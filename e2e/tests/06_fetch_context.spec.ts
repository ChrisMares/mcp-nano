import { test, expect } from '@playwright/test'
import { installTauriMock, getInvocations } from '../mocks/tauri'

test.describe('06 Fetch Context', () => {
  test('switches modes, filters, sliders, fetches results, expands/copies, and opens graph', async ({ page }) => {
    await installTauriMock(page)
    await page.goto('/query/fetch')

    await expect(page.getByRole('heading', { name: 'Fetch Context' })).toBeVisible()
    await page.getByRole('radio', { name: 'Symbol lookup' }).click()
    await expect(page.getByLabel('Symbol')).toBeVisible()
    await expect(page.getByLabel('Relation')).toBeVisible()

    await page.getByRole('radio', { name: 'Semantic search' }).click()
    await page.getByLabel('Query').fill('how does auth work')
    await page.getByRole('button', { name: 'Fetch Context' }).click()

    await expect(page.getByRole('button', { name: 'Open in Graph' })).toBeVisible()
    await expect(page.getByRole('button', { name: 'Expand All' })).toBeVisible()
    await expect(page.getByRole('button', { name: 'Copy' })).toBeVisible()

    await page.getByRole('button', { name: 'Expand All' }).click()
    await expect(page.getByRole('button', { name: 'Collapse', exact: true })).toBeVisible()

    await page.getByRole('button', { name: 'Copy' }).click()
    await expect(page.getByRole('button', { name: 'Copied' })).toBeVisible()

    await page.getByRole('button', { name: 'Open in Graph' }).click()
    const calls = await getInvocations(page)
    expect(
      calls.some(
        (c) =>
          c.cmd === 'open_graph_viewer' &&
          c.args.repo === 'alpha-service' &&
          c.args.nodeId === 'alpha-service::src/auth.rs::authenticate',
      ),
    ).toBe(true)
  })
})
