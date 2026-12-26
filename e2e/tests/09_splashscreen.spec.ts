import { test, expect } from '@playwright/test'

test.describe('09 Splashscreen', () => {
  test('renders 600x440 black starfield, centered rocket stage, and LOADING text', async ({ page }) => {
    await page.setViewportSize({ width: 600, height: 440 })
    await page.goto('/splashscreen.html')

    const stage = page.locator('.stage')
    const stageBox = (await stage.boundingBox())!
    expect(Math.round(stageBox.width)).toBe(72)
    expect(Math.round(stageBox.height)).toBe(96)
    expect(Math.abs(stageBox.x + stageBox.width / 2 - 300)).toBeLessThan(2)

    await expect(page.locator('.loading')).toContainText('LOADING')
    const bg = await page.evaluate(() => getComputedStyle(document.body).backgroundColor)
    expect(bg).toBe('rgb(0, 0, 0)')

    await page.screenshot({ path: 'e2e/baselines/splashscreen.png' })
  })
})
