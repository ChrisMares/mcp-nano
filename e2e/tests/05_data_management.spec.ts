import { test, expect } from '@playwright/test'
import { installTauriMock } from '../mocks/tauri'

test.describe('05 Data Management', () => {
  test('renders max-w-788 layout, default-first groups, GUID stripping, and delete modals', async ({ page }) => {
    await installTauriMock(page)
    await page.goto('/embed/data')

    const root = page.getByRole('heading', { name: 'Data Management' }).locator('xpath=ancestor::div[contains(@class,"max-w-[788px]")]')
    const rootBox = (await root.boundingBox())!
    expect(rootBox.width).toBeLessThanOrEqual(789)

    await expect(page.getByText('alpha-service')).toBeVisible()
    await expect(page.getByText('beta-web')).toBeVisible()

    const defaultBtn = page.getByRole('button', { name: /default/ })
    const productBtn = page.getByRole('button', { name: /product/ })
    const defBox = (await defaultBtn.boundingBox())!
    const prodBox = (await productBtn.boundingBox())!
    expect(defBox.y).toBeLessThan(prodBox.y)

    await defaultBtn.click()
    await expect(page.getByText('architecture.pdf')).toBeVisible()
    await expect(page.getByText('11111111-2222-3333-4444-555555555555_architecture.pdf')).toHaveCount(0)

    await page.getByRole('button', { name: 'Delete All' }).first().click()
    const modal = page.getByRole('heading', { name: 'Delete All Codebase' }).locator('xpath=..')
    const modalBox = (await modal.boundingBox())!
    expect(Math.abs(modalBox.x + modalBox.width / 2 - 550)).toBeLessThan(20)
    expect(Math.abs(modalBox.y + modalBox.height / 2 - 475)).toBeLessThan(20)

    const confirmBtn = modal.getByRole('button', { name: 'Delete' })
    await expect(confirmBtn).toBeDisabled()
    await modal.getByPlaceholder('Type delete to confirm').fill('DELETE')
    await expect(confirmBtn).toBeEnabled()
    await confirmBtn.click()
    await expect(page.getByText('No repos embedded yet.')).toBeVisible()
  })
})
