import fs from 'node:fs'
import path from 'node:path'
import { test } from '@playwright/test'
import { installTauriMock, emitTauriEvent } from '../mocks/tauri'

const TOKEN_NAMES = [
  '--background',
  '--foreground',
  '--card',
  '--card-foreground',
  '--primary',
  '--primary-foreground',
  '--secondary',
  '--secondary-foreground',
  '--muted',
  '--muted-foreground',
  '--accent',
  '--accent-foreground',
  '--destructive',
  '--border',
  '--input',
  '--ring',
  '--success',
  '--success-foreground',
  '--warning',
  '--warning-foreground',
  '--info',
  '--info-foreground',
  '--brand-gold',
  '--brand-gold-bright',
  '--brand-cyan',
  '--brand-cyan-light',
  '--brand-surface',
  '--brand-surface-raised',
  '--sidebar',
  '--sidebar-foreground',
  '--sidebar-border',
  '--sidebar-ring',
]

const ROUTES: Array<{ name: string; path: string }> = [
  { name: 'dashboard', path: '/dashboard' },
  { name: 'upload_step1', path: '/embed/upload' },
  { name: 'data_management', path: '/embed/data' },
  { name: 'fetch_context', path: '/query/fetch' },
  { name: 'mcp_create', path: '/mcp/create' },
  { name: 'mcp_manage', path: '/mcp/manage' },
  { name: 'mcp_connect', path: '/mcp/connect' },
  { name: 'settings', path: '/settings' },
]

test('extract design spec and golden screenshots (light + dark)', async ({ page }) => {
  const outDir = path.resolve('e2e/baselines')
  fs.mkdirSync(path.join(outDir, 'light'), { recursive: true })
  fs.mkdirSync(path.join(outDir, 'dark'), { recursive: true })

  const spec: Record<string, unknown> = {
    viewport: { width: 1100, height: 950 },
    tokens: { light: {}, dark: {} },
    logoBlocks: { light: {}, dark: {} },
    layout: {},
  }

  for (const theme of ['light', 'dark'] as const) {
    await installTauriMock(page, {
      theme,
      activeJobs: {
        jobs: [
          {
            job_id: 'j-sample',
            status: 'RUNNING',
            progress_percentage: 42,
            file_name: 'mcp-nano.zip',
            created_at: '2026-12-26T00:00:00Z',
          },
        ],
        total_count: 1,
      },
    })
    await page.goto('/dashboard')
    await page.waitForTimeout(150)

    const extracted = await page.evaluate((names) => {
      const probe = document.createElement('div')
      document.body.appendChild(probe)
      const tokens: Record<string, string> = {}
      const canvas = document.createElement('canvas')
      canvas.width = 1
      canvas.height = 1
      const ctx = canvas.getContext('2d')!

      const toHex = (cssColor: string) => {
        ctx.clearRect(0, 0, 1, 1)
        ctx.fillStyle = '#000000'
        ctx.fillStyle = cssColor
        ctx.fillRect(0, 0, 1, 1)
        const [r, g, b, a] = ctx.getImageData(0, 0, 1, 1).data
        const h = (n: number) => n.toString(16).padStart(2, '0')
        return a === 255 ? `#${h(r)}${h(g)}${h(b)}` : `#${h(r)}${h(g)}${h(b)}${h(a)}`
      }

      for (const name of names) {
        probe.style.color = `var(${name})`
        const computed = getComputedStyle(probe).color
        tokens[name] = toHex(computed)
      }
      probe.remove()

      const logoBlocks: Record<string, string> = {}
      for (let i = 1; i <= 9; i++) {
        const el = document.createElementNS('http://www.w3.org/2000/svg', 'rect')
        el.setAttribute('class', `logo-block-${i}`)
        const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg')
        svg.appendChild(el)
        document.body.appendChild(svg)
        const fill = getComputedStyle(el).fill
        logoBlocks[`logo-block-${i}`] = toHex(fill)
        svg.remove()
      }

      const rectOf = (sel: string) => {
        const el = document.querySelector(sel)
        if (!el) return null
        const r = el.getBoundingClientRect()
        return { x: Math.round(r.x), y: Math.round(r.y), width: Math.round(r.width), height: Math.round(r.height) }
      }

      return {
        tokens,
        logoBlocks,
        layout: {
          sidebar: rectOf('aside'),
          header: rectOf('header'),
          main: rectOf('main'),
          logoContainer: rectOf('.logo-container'),
        },
      }
    }, TOKEN_NAMES)

    ;(spec.tokens as Record<string, unknown>)[theme] = extracted.tokens
    ;(spec.logoBlocks as Record<string, unknown>)[theme] = extracted.logoBlocks
    if (theme === 'light') spec.layout = extracted.layout

    for (const route of ROUTES) {
      await page.goto(route.path)
      await page.waitForTimeout(150)
      await page.screenshot({ path: path.join(outDir, theme, `${route.name}.png`) })
    }

    await page.goto('/embed/upload')
    await page.getByRole('button', { name: /Code \/ Code Repository/ }).click()
    await page.getByRole('button', { name: /Zip Repository/ }).click()
    await emitTauriEvent(page, 'job_progress', {
      job_id: 'j-sample',
      percentage: 42,
      status: 'RUNNING',
      file_name: 'mcp-nano.zip',
      message: 'Embedding batches 2/6',
    })
    await page.waitForTimeout(400)
    await page.screenshot({ path: path.join(outDir, theme, 'upload_dropzone_progress.png') })
  }

  fs.writeFileSync(path.join(outDir, 'design-spec.json'), JSON.stringify(spec, null, 2))
})
