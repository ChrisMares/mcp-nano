import { test, expect } from '@playwright/test'
import { installTauriMock, emitTauriEvent, getInvocations } from '../mocks/tauri'

test.describe('04 Job Progress Bar & Lifecycle', () => {
  test('progress bar advances monotonically, aligns horizontally, cancels, and completes', async ({ page }) => {
    await installTauriMock(page, {
      activeJobs: {
        jobs: [
          {
            job_id: 'j-active',
            status: 'RUNNING',
            progress_percentage: 20,
            file_name: 'repo-large.zip',
            created_at: '2026-12-26T00:00:00Z',
          },
          {
            job_id: 'j-pending',
            status: 'PENDING',
            progress_percentage: 0,
            file_name: 'queued-doc.pdf',
            created_at: '2026-12-26T00:00:01Z',
          },
        ],
        total_count: 2,
      },
    })
    await page.goto('/embed/upload')

    const panel = page.getByRole('heading', { name: 'Embedding Status' }).locator('xpath=..')
    await expect(panel).toBeVisible()
    await expect(page.getByText('repo-large.zip')).toBeVisible()
    await expect(page.getByText('queued-doc.pdf')).toBeVisible()

    const fill = panel.locator('.bg-info.rounded-full.transition-\\[width\\]')
    const track = fill.locator('xpath=..')
    const trackBox = (await track.boundingBox())!
    expect(Math.round(trackBox.height)).toBe(6)

    const pctAt = async () => {
      const fb = (await fill.boundingBox())!
      return fb.width / trackBox.width
    }

    await expect(page.getByText('20%')).toBeVisible()

    await emitTauriEvent(page, 'job_progress', {
      job_id: 'j-active',
      percentage: 60,
      status: 'RUNNING',
      file_name: 'repo-large.zip',
      message: 'Embedding batch 3/5',
    })
    await expect(page.getByText('60%')).toBeVisible()
    await expect(page.getByText('Embedding batch 3/5')).toBeVisible()
    await page.waitForTimeout(350)
    expect(await pctAt()).toBeGreaterThan(0.55)
    expect(await pctAt()).toBeLessThan(0.65)

    // Stale lower percentage must NOT rewind the bar
    await emitTauriEvent(page, 'job_progress', {
      job_id: 'j-active',
      percentage: 35,
      status: 'RUNNING',
      file_name: 'repo-large.zip',
      message: 'Stale event',
    })
    await expect(page.getByText('60%')).toBeVisible()
    await expect(page.getByText('35%')).toHaveCount(0)

    // Cancel modal is centered over viewport
    await page.getByRole('button', { name: 'Cancel repo-large.zip' }).click()
    const modal = page.getByRole('heading', { name: 'Cancel job' }).locator('xpath=..')
    const modalBox = (await modal.boundingBox())!
    expect(Math.abs(modalBox.x + modalBox.width / 2 - 550)).toBeLessThan(20)
    expect(Math.abs(modalBox.y + modalBox.height / 2 - 475)).toBeLessThan(20)

    await page.getByRole('button', { name: 'Keep running' }).click()
    await expect(page.getByRole('heading', { name: 'Cancel job' })).toHaveCount(0)

    // Finish active job -> moves to Completed row
    await emitTauriEvent(page, 'job_finished', {
      job_id: 'j-active',
      percentage: 100,
      status: 'FINISHED',
      file_name: 'repo-large.zip',
      message: 'Done',
    })
    await expect(page.getByText('Completed')).toBeVisible()

    // Cancel pending job through modal
    await page.getByRole('button', { name: 'Cancel queued-doc.pdf' }).click()
    await page.getByRole('button', { name: 'Cancel job' }).click()
    const calls = await getInvocations(page)
    expect(calls.some((c) => c.cmd === 'cancel_job' && c.args.jobId === 'j-pending')).toBe(true)

    await emitTauriEvent(page, 'job_cancelled', {
      job_id: 'j-pending',
      percentage: 100,
      status: 'CANCELLED',
      file_name: 'queued-doc.pdf',
      message: 'Cancelled by user',
    })
    await expect(page.getByText('Cancelled', { exact: true })).toBeVisible()
  })
})
