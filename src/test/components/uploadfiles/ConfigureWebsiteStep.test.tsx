import { render, screen, fireEvent } from '@testing-library/react'
import { describe, it, expect, vi } from 'vitest'
import ConfigureWebsiteStep, { CHUNK_SIZE_MAX, CHUNK_SIZE_MIN } from '@/components/uploadfiles/ConfigureWebsiteStep'

const defaults = {
  websiteUrl: '',
  depth: 1,
  sameDomainOnly: true,
  renderJavascript: false,
  chunkSize: 448,
  chunkOverlap: 50,
  isCrawling: false,
  onUrlChange: vi.fn(),
  onDepthChange: vi.fn(),
  onSameDomainChange: vi.fn(),
  onRenderJavascriptChange: vi.fn(),
  onChunkSizeChange: vi.fn(),
  onChunkOverlapChange: vi.fn(),
  onCancelCrawl: vi.fn(),
  onBack: vi.fn(),
  onNext: vi.fn(),
}

describe('ConfigureWebsiteStep', () => {
  it('gates Start Crawl on having a URL and forwards input changes', () => {
    const onUrlChange = vi.fn()
    const onSameDomainChange = vi.fn()
    const { rerender } = render(
      <ConfigureWebsiteStep
        {...defaults}
        onUrlChange={onUrlChange}
        onSameDomainChange={onSameDomainChange}
      />,
    )

    expect(screen.getByRole('button', { name: 'Start Crawl' })).toBeDisabled()

    fireEvent.change(screen.getByPlaceholderText('https://docs.example.com'), {
      target: { value: 'https://mysite.com' },
    })
    expect(onUrlChange).toHaveBeenCalledWith('https://mysite.com')

    fireEvent.click(screen.getByLabelText('Only crawl current site section'))
    expect(onSameDomainChange).toHaveBeenCalledWith(false)

    rerender(<ConfigureWebsiteStep {...defaults} websiteUrl="https://mysite.com" />)
    expect(screen.getByRole('button', { name: 'Start Crawl' })).toBeEnabled()
  })

  it('locks controls, shows live crawl status, and allows cancelling while crawling', () => {
    const onCancelCrawl = vi.fn()
    render(
      <ConfigureWebsiteStep
        {...defaults}
        websiteUrl="https://gojs.net/latest/api/"
        isCrawling={true}
        crawlFoundCount={2}
        crawlCurrentUrl="https://gojs.net/latest/api/symbols/Diagram.html"
        onCancelCrawl={onCancelCrawl}
      />,
    )

    expect(screen.getByPlaceholderText('https://docs.example.com')).toBeDisabled()
    expect(screen.getByLabelText('Only crawl current site section')).toBeDisabled()
    expect(screen.getByText(/2 found/)).toBeInTheDocument()

    fireEvent.click(screen.getByTitle('cancel'))
    expect(onCancelCrawl).toHaveBeenCalledOnce()
  })

  it('forwards chunk size and overlap changes', () => {
    const onChunkSizeChange = vi.fn()
    const onChunkOverlapChange = vi.fn()
    render(
      <ConfigureWebsiteStep
        {...defaults}
        onChunkSizeChange={onChunkSizeChange}
        onChunkOverlapChange={onChunkOverlapChange}
      />,
    )

    fireEvent.change(screen.getByLabelText('Chunk size (tokens)'), { target: { value: '256' } })
    expect(onChunkSizeChange).toHaveBeenCalledWith(256)

    fireEvent.change(screen.getByLabelText('Chunk overlap (tokens)'), { target: { value: '0' } })
    expect(onChunkOverlapChange).toHaveBeenCalledWith(0)
  })

  it('blocks Start Crawl and explains while the chunk settings are invalid', () => {
    const url = 'https://mysite.com'
    const { rerender } = render(<ConfigureWebsiteStep {...defaults} websiteUrl={url} chunkSize={10} />)

    expect(screen.getByRole('alert')).toHaveTextContent(
      `Chunk size must be a whole number from ${CHUNK_SIZE_MIN} to ${CHUNK_SIZE_MAX} tokens.`,
    )
    expect(screen.getByRole('button', { name: 'Start Crawl' })).toBeDisabled()

    rerender(<ConfigureWebsiteStep {...defaults} websiteUrl={url} chunkSize={256} chunkOverlap={256} />)
    expect(screen.getByRole('alert')).toHaveTextContent('Chunk overlap must be')
    expect(screen.getByRole('button', { name: 'Start Crawl' })).toBeDisabled()

    rerender(<ConfigureWebsiteStep {...defaults} websiteUrl={url} chunkSize={256} chunkOverlap={64} />)
    expect(screen.queryByRole('alert')).toBeNull()
    expect(screen.getByRole('button', { name: 'Start Crawl' })).toBeEnabled()
  })

  it('caps the chunk size at what the embedding model can read', () => {
    render(<ConfigureWebsiteStep {...defaults} />)

    expect(screen.getByLabelText('Chunk size (tokens)')).toHaveAttribute('max', String(CHUNK_SIZE_MAX))
  })
})
