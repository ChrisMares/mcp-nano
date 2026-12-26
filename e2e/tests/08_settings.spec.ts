import { test, expect } from '@playwright/test'
import { installTauriMock, defaultBackendStatus } from '../mocks/tauri'

test.describe('08 Settings', () => {
  test('shows version, model device pills, cpu fallback reason, and storage paths', async ({ page }) => {
    await installTauriMock(page, {
      backendStatus: {
        ...defaultBackendStatus,
        model_statuses: [
          { role: 'Dense', model: 'snowflake-arctic-embed-xs', device: 'CUDA (GPU)', cpu_reason: null },
          { role: 'Reranker', model: 'ms-marco-MiniLM-L6-v2', device: 'CPU', cpu_reason: 'VRAM limit' },
        ],
      },
    })
    await page.goto('/settings')

    await expect(page.getByRole('heading', { name: 'Settings' })).toBeVisible()
    await expect(page.getByText('Application Version')).toBeVisible()
    await expect(page.getByText('snowflake-arctic-embed-xs')).toBeVisible()
    await expect(page.getByText('VRAM limit')).toBeVisible()
    await expect(page.getByText('/home/user/.local/share/mcp-nano/qdrant')).toBeVisible()
    await expect(page.getByText('/home/user/.local/share/mcp-nano/app.db')).toBeVisible()
    await expect(page.getByText('24.0 KB')).toBeVisible()
  })
})
