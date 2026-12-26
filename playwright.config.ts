import { defineConfig } from '@playwright/test'

export default defineConfig({
  testDir: './e2e',
  timeout: 30_000,
  expect: {
    timeout: 5_000,
  },
  fullyParallel: true,
  retries: 0,
  reporter: [['list']],
  use: {
    baseURL: 'http://localhost:18674',
    viewport: { width: 1100, height: 950 },
    channel: 'chrome',
    headless: true,
    colorScheme: 'light',
    reducedMotion: 'reduce',
    permissions: ['clipboard-read', 'clipboard-write'],
  },
  webServer: {
    command: 'npm run dev',
    url: 'http://localhost:18674',
    reuseExistingServer: true,
    timeout: 30_000,
  },
})
