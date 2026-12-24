import { screen } from '@testing-library/react'
import { describe, it, expect } from 'vitest'
import JobStatusPanel from '@/components/uploadfiles/JobStatusPanel'
import { renderWithProviders } from '../../helpers'

describe('JobStatusPanel', () => {
  it('renders nothing when idle and shows submitting state while queuing', () => {
    const { container, rerender } = renderWithProviders(
      <JobStatusPanel processing={false} activeJobs={[]} completedJobs={[]} />,
    )
    expect(container.innerHTML).toBe('')

    rerender(<JobStatusPanel processing={true} activeJobs={[]} completedJobs={[]} />)
    expect(screen.getByText('Submitting files for processing...')).toBeInTheDocument()
  })

  it('displays active queue position, progress, and terminal job outcomes', () => {
    renderWithProviders(
      <JobStatusPanel
        processing={false}
        activeJobs={[
          {
            job_id: 'j1',
            status: 'RUNNING',
            progress_percentage: 50,
            file_name: 'test.pdf',
            created_at: null,
            message: 'Embedding batches 2/4',
          },
          {
            job_id: 'j2',
            status: 'PENDING',
            progress_percentage: 0,
            file_name: 'queued.pdf',
            created_at: null,
            queue_position: 3,
            total_in_queue: 7,
          },
        ]}
        completedJobs={[
          {
            job_id: 'j-fail',
            status: 'FAILED',
            progress_percentage: 100,
            file_name: 'bad.pdf',
            created_at: null,
            message: 'pdf-extract panicked',
          },
          {
            job_id: 'j-cancel',
            status: 'CANCELLED',
            progress_percentage: 100,
            file_name: 'stopped.zip',
            created_at: null,
            message: 'Cancelled by user',
          },
        ]}
      />,
    )

    expect(screen.getByText('50%')).toBeInTheDocument()
    expect(screen.getByText('#3 of 7 in queue')).toBeInTheDocument()
    expect(screen.getByText('pdf-extract panicked')).toBeInTheDocument()
    expect(screen.getByText('Cancelled by user')).toBeInTheDocument()
  })

  it('falls back to Untitled when file_name is missing instead of showing raw job_id', () => {
    renderWithProviders(
      <JobStatusPanel
        processing={false}
        activeJobs={[
          {
            job_id: 'abc-123-guid',
            status: 'PENDING',
            progress_percentage: 0,
            file_name: null,
            created_at: null,
          },
        ]}
        completedJobs={[]}
      />,
    )

    expect(screen.getByText('Untitled')).toBeInTheDocument()
    expect(screen.queryByText('abc-123-guid')).not.toBeInTheDocument()
  })
})
