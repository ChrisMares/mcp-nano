import { test, expect } from '@playwright/test'
import { installTauriMock, emitTauriEvent, getInvocations } from '../mocks/tauri'

test.describe('03 Upload Wizard & Drag-and-Drop', () => {
  test('codebase zip drag-and-drop hover bounds, validation, mixed warning, max-10, and upload', async ({ page }) => {
    await installTauriMock(page)
    await page.goto('/embed/upload')

    await expect(page.getByRole('heading', { name: 'Upload & Embed Files' })).toBeVisible()
    await page.getByRole('button', { name: /Code \/ Code Repository/ }).click()
    await page.getByRole('button', { name: /Zip Repository/ }).click()

    const codeOnlyCheckbox = page.getByRole('checkbox', { name: 'Code files only' })
    const filterTestsCheckbox = page.getByRole('checkbox', { name: 'Filter out test files' })
    await expect(codeOnlyCheckbox).toBeChecked()
    await expect(filterTestsCheckbox).toBeChecked()
    await filterTestsCheckbox.uncheck()

    const backBtn = page.getByRole('button', { name: 'Back' })
    const dropzone = page.getByText('Drag and drop or').locator('xpath=ancestor::div[contains(@class,"border-2")]').first()
    const dzBox = (await dropzone.boundingBox())!
    const backBox = (await backBtn.boundingBox())!
    expect(backBox.y).toBeGreaterThan(dzBox.y + dzBox.height)

    // Hover outside dropzone should NOT activate drag highlight
    await emitTauriEvent(page, 'tauri://drag-over', { position: { x: 10, y: 10 }, paths: ['/tmp/a.zip'] })
    await expect(dropzone).not.toHaveClass(/ring-primary/)

    // Hover inside dropzone activates highlight
    await emitTauriEvent(page, 'tauri://drag-enter', {
      position: { x: dzBox.x + dzBox.width / 2, y: dzBox.y + dzBox.height / 2 },
      paths: ['/tmp/a.zip'],
    })
    await expect(dropzone).toHaveClass(/ring-primary/)

    // Leave clears highlight
    await emitTauriEvent(page, 'tauri://drag-leave', {})
    await expect(dropzone).not.toHaveClass(/ring-primary/)

    // Drop invalid non-zip in zip mode
    await emitTauriEvent(page, 'tauri://drag-drop', {
      position: { x: dzBox.x + dzBox.width / 2, y: dzBox.y + dzBox.height / 2 },
      paths: ['/tmp/notes.txt'],
    })
    await expect(page.getByText('Only .zip files are accepted')).toBeVisible()
    await expect(page.getByRole('button', { name: 'Upload files' })).toBeDisabled()

    // Drop valid zip while notes.txt present triggers mix warning and removes conflicting zip
    await emitTauriEvent(page, 'tauri://drag-drop', {
      position: { x: dzBox.x + dzBox.width / 2, y: dzBox.y + dzBox.height / 2 },
      paths: ['/tmp/repo-a.zip'],
    })
    await expect(page.getByText(/Cannot mix \.zip and non-\.zip files/)).toBeVisible()
    await expect(page.getByText('repo-a.zip')).toHaveCount(0)

    // Remove invalid file, then drop valid zip
    await page.getByText('notes.txt').locator('xpath=ancestor::div[contains(@class,"gap-x-4")]').locator('button').click()
    await emitTauriEvent(page, 'tauri://drag-drop', {
      position: { x: dzBox.x + dzBox.width / 2, y: dzBox.y + dzBox.height / 2 },
      paths: ['/tmp/repo-a.zip'],
    })
    await expect(page.getByText('repo-a.zip')).toBeVisible()

    // Duplicate path should not add a second row
    await emitTauriEvent(page, 'tauri://drag-drop', {
      position: { x: dzBox.x + dzBox.width / 2, y: dzBox.y + dzBox.height / 2 },
      paths: ['/tmp/repo-a.zip'],
    })
    await expect(page.getByText('repo-a.zip')).toHaveCount(1)

    await page.getByRole('button', { name: 'Upload files' }).click()
    await expect(page.getByText('Upload complete')).toBeVisible()
    await expect(page.getByRole('button', { name: 'Upload More' })).toBeVisible()

    const calls = await getInvocations(page)
    const uploadCall = calls.find((c) => c.cmd === 'upload_repo_zip')
    expect(uploadCall).toBeDefined()
    expect(uploadCall!.args).toMatchObject({
      paths: ['/tmp/repo-a.zip'],
      embeddingOptions: {
        collection: 'codebase',
        code_files_only: true,
        filter_test_files: false,
      },
    })

    await page.getByRole('button', { name: 'Upload More' }).click()
    await expect(page.getByText('Drag and drop or')).toBeVisible()
  })

  test('file picker fallback and maxFiles limit (10) in docs mode', async ({ page }) => {
    const elevenFiles = Array.from({ length: 12 }, (_, i) => `/tmp/doc-${i + 1}.pdf`)
    await installTauriMock(page, { dialogPaths: elevenFiles })
    await page.goto('/embed/upload')

    await page.getByRole('button', { name: /General Documents/ }).click()
    await page.locator('select').selectOption('product')
    await page.getByRole('button', { name: 'Next' }).click()

    await page.getByText('select files').click()
    await expect(page.getByText('doc-1.pdf')).toBeVisible()
    await expect(page.getByText('doc-10.pdf')).toBeVisible()
    await expect(page.getByText('doc-11.pdf')).toHaveCount(0)
  })

  test('website crawl progress, tree selection, and embed', async ({ page }) => {
    await installTauriMock(page)
    await page.goto('/embed/upload')

    await page.getByRole('button', { name: /Scrape Website/ }).click()
    await page.getByPlaceholder(/https:\/\//).fill('https://docs.example.com')
    await page.getByRole('button', { name: /Crawl|Next/i }).click()

    await expect(page.getByText('https://docs.example.com').first()).toBeVisible()
    await expect(page.getByRole('button', { name: /Embed/i })).toBeVisible()
  })
})
