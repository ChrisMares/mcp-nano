import { test, expect } from '@playwright/test'
import { installTauriMock } from '../mocks/tauri'

test.describe('02 Dashboard', () => {
  test('renders 3-column getting started grid and overview stats when populated', async ({ page }) => {
    await installTauriMock(page)
    await page.goto('/dashboard')

    await expect(page.getByRole('heading', { name: 'Welcome to MCP Nano' })).toBeVisible()
    const ctas = [
      page.getByRole('link', { name: 'Start Embedding' }),
      page.getByRole('link', { name: 'Try a Search' }),
      page.getByRole('link', { name: 'Create a Server' }),
    ]
    const boxes = await Promise.all(ctas.map((c) => c.boundingBox()))
    expect(boxes.every(Boolean)).toBe(true)
    expect(Math.abs(boxes[0]!.y - boxes[1]!.y)).toBeLessThan(2)
    expect(Math.abs(boxes[1]!.y - boxes[2]!.y)).toBeLessThan(2)
    expect(boxes[0]!.x).toBeLessThan(boxes[1]!.x)
    expect(boxes[1]!.x).toBeLessThan(boxes[2]!.x)

    await expect(page.getByRole('link', { name: /Repositories\s*2/ })).toBeVisible()
    await expect(page.getByRole('link', { name: /Documents\s*4/ })).toBeVisible()
    await expect(page.getByRole('link', { name: /MCP Servers\s*1/ })).toBeVisible()
    await expect(page.getByRole('link', { name: /MCP Tools\s*1/ })).toBeVisible()
  })

  test('disables steps 2 and 3 when no data is embedded', async ({ page }) => {
    await installTauriMock(page, {
      files: { repos: [], documents: [] },
      websites: { websites: [] },
      servers: { servers: [] },
    })
    await page.goto('/dashboard')

    await expect(page.getByRole('link', { name: 'Start Embedding' })).toBeVisible()
    await expect(page.getByRole('link', { name: 'Try a Search' })).toHaveCount(0)
    await expect(page.getByRole('link', { name: 'Create a Server' })).toHaveCount(0)
    await expect(page.getByText('Embed data first')).toHaveCount(2)
  })
})
