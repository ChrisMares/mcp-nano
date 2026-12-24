import { describe, expect, it, vi } from 'vitest'
import { screen } from '@testing-library/react'
import { renderWithProviders } from '../helpers'

const { useBackendStatus } = vi.hoisted(() => ({ useBackendStatus: vi.fn() }))

vi.mock('@/hooks/use-backend-status', () => ({ useBackendStatus }))

import Settings from '@/pages/Settings'
import EmbeddingDeviceBadge from '@/components/header/EmbeddingDeviceBadge'

describe('Embedding device badge', () => {
  it('updates when dense inference falls back from GPU to CPU', () => {
    useBackendStatus.mockReturnValue({
      embedders_ready: true,
      embedding_device: 'CUDA (GPU)',
      model_statuses: [{ role: 'Reranking', cpu_reason: 'Reranker unavailable' }],
    })
    const { rerender } = renderWithProviders(<EmbeddingDeviceBadge />)
    expect(screen.getByRole('status')).toHaveAccessibleName('Embedding device: CUDA (GPU)')

    useBackendStatus.mockReturnValue({
      embedders_ready: true,
      embedding_device: 'CPU (GPU fallback)',
      model_statuses: [{ role: 'Dense', cpu_reason: 'Insufficient GPU memory.' }],
    })
    rerender(<EmbeddingDeviceBadge />)
    expect(screen.getByRole('status')).toHaveTextContent('CPU fallback')
    expect(screen.getByRole('status')).toHaveAccessibleName(/Insufficient GPU memory/)
  })
})

describe('Settings', () => {
  it('displays model fallback reasons and formatted log size', () => {
    useBackendStatus.mockReturnValue({
      qdrant_storage_path: '/data/qdrant',
      sqlite_path: '/data/app.db',
      logs_path: '/data/logs',
      logs_size_bytes: 1536,
      model_statuses: [
        { role: 'Dense', model: 'Snowflake Arctic Embed XS', device: 'CUDA (GPU)', cpu_reason: null },
        { role: 'Reranking', model: 'MS MARCO MiniLM L6 v2', device: 'CPU', cpu_reason: 'CUDA initialization failed.' },
      ],
    })

    renderWithProviders(<Settings />)

    expect(screen.getByText('CUDA initialization failed.')).toBeInTheDocument()
    expect(screen.getByText('1.5 KB')).toBeInTheDocument()
  })
})
