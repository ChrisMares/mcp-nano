import { render, screen, fireEvent } from '@testing-library/react'
import { describe, it, expect, vi } from 'vitest'
import ConfigureWebsiteStep from '@/components/uploadfiles/ConfigureWebsiteStep'

const defaults = {
  websiteUrl: '',
  depth: 1,
  sameDomainOnly: true,
  renderJavascript: false,
  isCrawling: false,
  onUrlChange: vi.fn(),
  onDepthChange: vi.fn(),
  onSameDomainChange: vi.fn(),
  onRenderJavascriptChange: vi.fn(),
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

  it('does not expose chunk size or overlap controls', () => {
    render(<ConfigureWebsiteStep {...defaults} />)

    expect(screen.queryByLabelText('Chunk size (tokens)')).toBeNull()
    expect(screen.queryByLabelText('Chunk overlap (tokens)')).toBeNull()
    expect(screen.queryByRole('alert')).toBeNull()
  })
})
