import React from "react";
import { ArrowLeft, ArrowRight, Loader2, X } from "lucide-react";
import { wizardNav, btnPrimary, btnSecondary, fieldLabel, textInput, sliderBounds, alertValidation } from "@/styles/classes";

export const CHUNK_SIZE_MIN = 64;
// The embedding model truncates its input at 512 tokens.
export const CHUNK_SIZE_MAX = 512;

export const validateChunkSettings = (size: number, overlap: number): string | null => {
  if (!Number.isInteger(size) || size < CHUNK_SIZE_MIN || size > CHUNK_SIZE_MAX) {
    return `Chunk size must be a whole number from ${CHUNK_SIZE_MIN} to ${CHUNK_SIZE_MAX} tokens.`;
  }
  if (!Number.isInteger(overlap) || overlap < 0 || overlap >= size) {
    return "Chunk overlap must be a whole number from 0 up to one less than the chunk size.";
  }
  return null;
};

const toNumber = (value: string) => {
  const parsed = Number(value);
  return Number.isNaN(parsed) ? 0 : parsed;
};

interface Props {
  websiteUrl: string;
  depth: number;
  sameDomainOnly: boolean;
  renderJavascript: boolean;
  chunkSize: number;
  chunkOverlap: number;
  isCrawling: boolean;
  crawlCurrentUrl?: string | null;
  crawlFoundCount?: number;
  onUrlChange: (url: string) => void;
  onDepthChange: (depth: number) => void;
  onSameDomainChange: (val: boolean) => void;
  onRenderJavascriptChange: (val: boolean) => void;
  onChunkSizeChange: (val: number) => void;
  onChunkOverlapChange: (val: number) => void;
  onCancelCrawl: () => void;
  onBack: () => void;
  onNext: () => void;
}

const DEPTH_LABELS = ["This page only", "1 level deep", "2 levels deep", "3 levels deep", "4 levels deep", "5 levels deep"];

const ConfigureWebsiteStep: React.FC<Props> = ({
  websiteUrl,
  depth,
  sameDomainOnly,
  renderJavascript,
  chunkSize,
  chunkOverlap,
  isCrawling,
  crawlCurrentUrl = null,
  crawlFoundCount = 0,
  onUrlChange,
  onDepthChange,
  onSameDomainChange,
  onRenderJavascriptChange,
  onChunkSizeChange,
  onChunkOverlapChange,
  onCancelCrawl,
  onBack,
  onNext,
}) => {
  const chunkError = validateChunkSettings(chunkSize, chunkOverlap);
  const canProceed = !!websiteUrl.trim() && !isCrawling && !chunkError;

  return (
    <div>
      <h2 className="text-lg font-semibold text-foreground mb-1">Configure Website Crawl</h2>
      <p className="text-sm text-muted-foreground mb-5">Provide the URL to crawl.</p>

      <div className="mb-5">
        <label className={fieldLabel}>
          Website URL <span className="text-destructive">*</span>
        </label>
        <input
          type="url"
          className={textInput}
          placeholder="https://docs.example.com"
          value={websiteUrl}
          onChange={(e) => onUrlChange(e.target.value)}
          disabled={isCrawling}
        />
      </div>

      <div className="mb-5">
        <label
          className={`${fieldLabel} flex items-center gap-2 cursor-pointer`}
          title="Use an installed Chromium-family browser to execute JavaScript before extracting links.
          Use this for websites that are SPA's and do not have server-rendered HTML. This is slower, but more thorough."
        >
          <input
            type="checkbox"
            checked={renderJavascript}
            onChange={(e) => onRenderJavascriptChange(e.target.checked)}
            className="w-4 h-4 rounded border-border text-primary focus:ring-brand-cyan"
            disabled={isCrawling}
          />
          Render JavaScript
        </label>
        <p className="text-xs text-muted-foreground mt-1 ml-6">
          Client-rendered navigation if any Chromium browser is installed. Slower crawl, but more thorough.
        </p>
      </div>

      <div className="mb-5">
        <label
          className={`${fieldLabel} flex items-center gap-2 cursor-pointer`}
          title="When checked, the crawler stays on the starting host and path subtree. Uncheck to allow crawling outside that scope."
        >
          <input
            type="checkbox"
            checked={sameDomainOnly}
            onChange={(e) => onSameDomainChange(e.target.checked)}
            className="w-4 h-4 rounded border-border text-primary focus:ring-brand-cyan"
            disabled={isCrawling}
          />
          Only crawl current site section
        </label>
        <p className="text-xs text-muted-foreground mt-1 ml-6">
          When checked, only URLs under the starting host and path are crawled. For example, /docs/ excludes /blog/.
        </p>
      </div>

      <div className="mb-6">
        <label
          className={fieldLabel}
          title="The number of link levels to follow from the starting URL. Higher depth means the crawler explores more pages, but takes longer."
        >
          Crawl Depth — <span className="text-foreground font-semibold">{DEPTH_LABELS[depth]}</span>
        </label>
        <input
          type="range"
          min={0}
          max={5}
          step={1}
          value={depth}
          onChange={(e) => onDepthChange(Number(e.target.value))}
          className="w-full h-2 rounded-full appearance-none cursor-pointer accent-primary bg-muted"
          disabled={isCrawling}
        />
        <div className={sliderBounds}>
          <span>0 — page only</span>
          <span>5 — deep crawl</span>
        </div>
        <p className="text-xs text-muted-foreground mt-1">Higher depth adds more page-link discovery.</p>
      </div>

      <div className="mb-6 grid grid-cols-2 gap-4">
        <div>
          <label
            htmlFor="website-chunk-size"
            className={fieldLabel}
            title="How many tokens of text go into each embedded chunk. The embedding model reads at most 512 tokens per chunk."
          >
            Chunk size (tokens)
          </label>
          <input
            id="website-chunk-size"
            type="number"
            min={CHUNK_SIZE_MIN}
            max={CHUNK_SIZE_MAX}
            step={1}
            className={textInput}
            value={chunkSize}
            onChange={(e) => onChunkSizeChange(toNumber(e.target.value))}
            disabled={isCrawling}
          />
        </div>
        <div>
          <label
            htmlFor="website-chunk-overlap"
            className={fieldLabel}
            title="How many tokens neighbouring chunks share. Must be smaller than the chunk size."
          >
            Chunk overlap (tokens)
          </label>
          <input
            id="website-chunk-overlap"
            type="number"
            min={0}
            max={Math.max(chunkSize - 1, 0)}
            step={1}
            className={textInput}
            value={chunkOverlap}
            onChange={(e) => onChunkOverlapChange(toNumber(e.target.value))}
            disabled={isCrawling}
          />
        </div>
      </div>
      {chunkError ? (
        <p role="alert" className={`${alertValidation} mb-6`}>
          {chunkError}
        </p>
      ) : (
        <p className="text-xs text-muted-foreground mt-1 mb-6">
          Chunks are measured in tokens. The embedding model reads at most {CHUNK_SIZE_MAX} tokens per chunk.
        </p>
      )}

      {isCrawling && (
        <div className="flex items-center gap-2 mb-4 text-sm text-muted-foreground min-w-0">
          <button
            type="button"
            onClick={onCancelCrawl}
            title="cancel"
            aria-label="cancel crawl"
            className="shrink-0 flex items-center justify-center w-6 h-6 rounded-md border border-border text-foreground font-bold hover:bg-muted hover:border-foreground"
          >
            <X size={16} strokeWidth={3} />
          </button>
          <Loader2 size={16} className="animate-spin text-primary shrink-0" />
          <span className="truncate" title={crawlCurrentUrl ?? undefined}>
            {crawlCurrentUrl ? `Crawling ${crawlCurrentUrl}` : "Crawl in progress…"}
            {crawlFoundCount > 0 ? ` · ${crawlFoundCount} found` : ""}
          </span>
        </div>
      )}

      <div className={wizardNav}>
        <button onClick={onBack} className={btnSecondary}>
          <ArrowLeft size={16} /> Back
        </button>
        <button disabled={!canProceed} onClick={onNext} className={btnPrimary}>
          {isCrawling ? (
            <>
              <Loader2 size={16} className="animate-spin" /> Crawling...
            </>
          ) : (
            <>
              Start Crawl <ArrowRight size={16} />
            </>
          )}
        </button>
      </div>
    </div>
  );
};

export default ConfigureWebsiteStep;
