import { test, expect } from '@playwright/test'
import { installTauriMock, emitTauriEvent, defaultBackendStatus, getInvocations } from '../mocks/tauri'

test.describe('01 Shell & Navigation layout/behavior', () => {
  for (const vp of [
    { width: 1100, height: 950 },
    { width: 900, height: 700 },
  ]) {
    test(`shell regions do not overlap at ${vp.width}x${vp.height}`, async ({ page }) => {
      await page.setViewportSize(vp)
      await installTauriMock(page)
      await page.goto('/dashboard')

      const asideBox = await page.locator('aside').boundingBox()
      const headerBox = await page.locator('header').boundingBox()
      const mainBox = await page.locator('main').boundingBox()

      expect(asideBox).not.toBeNull()
      expect(headerBox).not.toBeNull()
      expect(mainBox).not.toBeNull()

      expect(asideBox!.x).toBe(0)
      expect(asideBox!.y).toBe(0)
      expect(Math.round(asideBox!.width)).toBe(225)
      expect(Math.round(asideBox!.height)).toBe(vp.height)

      expect(Math.round(headerBox!.x)).toBe(225)
      expect(headerBox!.y).toBe(0)
      expect(Math.round(headerBox!.width)).toBe(vp.width - 225)
      expect(Math.round(headerBox!.height)).toBe(64)

      expect(Math.round(mainBox!.x)).toBe(225)
      expect(Math.round(mainBox!.y)).toBe(64)
      expect(Math.round(mainBox!.width)).toBe(vp.width - 225)
      expect(Math.round(mainBox!.height)).toBe(vp.height - 64)
    })
  }

  test('header controls are right-aligned in exact order', async ({ page }) => {
    await installTauriMock(page)
    await page.goto('/dashboard')

    const badge = page.getByRole('status').filter({ hasText: /GPU|CPU|…/ })
    const themeBtn = page.locator('header button').first()
    const accountBtn = page.getByRole('button', { name: 'Account menu' })

    const badgeBox = (await badge.boundingBox())!
    const themeBox = (await themeBtn.boundingBox())!
    const accountBox = (await accountBtn.boundingBox())!

    expect(badgeBox.x + badgeBox.width).toBeLessThan(themeBox.x)
    expect(themeBox.x + themeBox.width).toBeLessThan(accountBox.x)
    expect(accountBox.x + accountBox.width).toBeGreaterThan(1000)

    const midY = (b: { y: number; height: number }) => b.y + b.height / 2
    expect(Math.abs(midY(badgeBox) - midY(themeBox))).toBeLessThan(4)
    expect(Math.abs(midY(themeBox) - midY(accountBox))).toBeLessThan(4)
  })

  test('sidebar vertical order, logo, icons, and Code Graph button', async ({ page }) => {
    await installTauriMock(page)
    await page.goto('/dashboard')

    const logo = page.getByRole('img', { name: 'mcp nano' })
    const dash = page.getByRole('link', { name: 'Dashboard' })
    const upload = page.getByRole('link', { name: 'Upload Files' })
    const data = page.getByRole('link', { name: 'Data Management' })
    const fetchCtx = page.getByRole('link', { name: 'Fetch Context' })
    const mcpCreate = page.getByRole('link', { name: 'Create', exact: true })
    const mcpManage = page.getByRole('link', { name: 'Manage', exact: true })
    const mcpConnect = page.getByRole('link', { name: 'Connect' })
    const codeGraph = page.getByRole('button', { name: 'Code Graph' })

    const boxes = await Promise.all([
      logo.boundingBox(),
      dash.boundingBox(),
      upload.boundingBox(),
      data.boundingBox(),
      fetchCtx.boundingBox(),
      mcpCreate.boundingBox(),
      mcpManage.boundingBox(),
      mcpConnect.boundingBox(),
      codeGraph.boundingBox(),
    ])
    for (const b of boxes) {
      expect(b).not.toBeNull()
      expect(b!.width).toBeGreaterThan(0)
      expect(b!.height).toBeGreaterThan(0)
    }
    for (let i = 0; i < boxes.length - 1; i++) {
      expect(boxes[i]!.y).toBeLessThan(boxes[i + 1]!.y)
    }
    expect(boxes[2]!.x).toBeGreaterThan(boxes[1]!.x)

    await codeGraph.click()
    const invocations = await getInvocations(page)
    expect(invocations.some((i) => i.cmd === 'open_graph_viewer')).toBe(true)
  })

  test('backend status banner, device badge states, theme toggle, and user dropdown', async ({ page }) => {
    await installTauriMock(page, {
      backendStatus: {
        ...defaultBackendStatus,
        qdrant_ready: false,
        embedders_ready: false,
        embedding_device: null,
        worker_ready: false,
      },
    })
    await page.goto('/dashboard')

    const banner = page.getByRole('status').filter({ hasText: 'Starting' })
    await expect(banner).toBeVisible()
    const bannerBox = (await banner.boundingBox())!
    const headerBox = (await page.locator('header').boundingBox())!
    const mainBox = (await page.locator('main').boundingBox())!
    expect(Math.round(bannerBox.y)).toBe(Math.round(headerBox.y + headerBox.height))
    expect(Math.round(mainBox.y)).toBe(Math.round(bannerBox.y + bannerBox.height))

    await emitTauriEvent(page, 'backend_status', {
      ...defaultBackendStatus,
      embedding_device: 'CPU (fallback)',
      model_statuses: [
        { role: 'Dense', model: 'snowflake-arctic-embed-xs', device: 'CPU', cpu_reason: 'CUDA unavailable' },
      ],
    })
    await expect(banner).toHaveCount(0)
    await expect(page.getByText('CPU fallback')).toBeVisible()

    const themeBtn = page.locator('header button').first()
    await themeBtn.click()
    await expect(page.locator('html')).toHaveClass(/dark/)
    await themeBtn.click()
    await expect(page.locator('html')).not.toHaveClass(/dark/)

    await page.getByRole('button', { name: 'Account menu' }).click()
    await expect(page.getByText('Local')).toBeVisible()
    await page.getByRole('link', { name: 'Settings' }).click()
    await expect(page).toHaveURL(/\/settings$/)
  })

  test('Code Graph error is surfaced inline', async ({ page }) => {
    await installTauriMock(page, { failCommands: { open_graph_viewer: 'GPU unavailable' } })
    await page.goto('/dashboard')
    await page.getByRole('button', { name: 'Code Graph' }).click()
    await expect(page.getByText('GPU unavailable')).toBeVisible()
  })
})
