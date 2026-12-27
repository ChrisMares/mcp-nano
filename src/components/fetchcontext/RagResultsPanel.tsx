import React, { useMemo, useRef, useState } from "react";
import { Copy, Check, ChevronsDownUp, ChevronsUpDown, Network } from "lucide-react";
import { JsonView, collapseAllNested, allExpanded, darkStyles, defaultStyles } from "react-json-view-lite";
import "react-json-view-lite/dist/index.css";
import { btnCopy } from "@/styles/classes";
import { errorMessage } from "@/lib/utils";
import { copyTextToClipboard } from "@/lib/clipboard";
import { openGraphViewer } from "@/utils/apicalls";
import type { RagResponse } from "@/types/rag";

interface Props {
  data?: RagResponse;
  theme: "light" | "dark";
}

const RagResultsPanel: React.FC<Props> = ({ data, theme }) => {
  const [copied, setCopied] = useState(false);
  const [expanded, setExpanded] = useState(false);
  const [graphError, setGraphError] = useState<string | null>(null);
  const scrollRef = useRef<HTMLDivElement | null>(null);
  const copyTimeout = useRef<ReturnType<typeof setTimeout> | null>(null);

  const handleCopy = async () => {
    await copyTextToClipboard(JSON.stringify(data, null, 2));
    setCopied(true);
    if (copyTimeout.current) clearTimeout(copyTimeout.current);
    copyTimeout.current = setTimeout(() => setCopied(false), 2000);
  };

  const handleToggleExpand = () => {
    const next = !expanded;
    setExpanded(next);
    if (next) setTimeout(() => scrollRef.current?.scrollIntoView({ behavior: "smooth", block: "end" }), 50);
  };

  const topGraphTarget = useMemo(() => {
    const candidates = [...(data?.results ?? []), ...(data?.related ?? [])];
    for (const item of candidates) {
      const nodeId = typeof item.metadata?.node_id === "string" ? item.metadata.node_id : "";
      if (!nodeId) continue;
      const repo = typeof item.metadata?.repo_name === "string" ? item.metadata.repo_name : undefined;
      return { nodeId, repo };
    }
    return null;
  }, [data]);

  const handleOpenGraph = async () => {
    if (!topGraphTarget) return;
    setGraphError(null);
    try {
      await openGraphViewer({
        repo: topGraphTarget.repo,
        nodeId: topGraphTarget.nodeId,
      });
    } catch (err) {
      setGraphError(errorMessage(err, "Failed to open graph viewer"));
    }
  };

  return (
    <div>
      <div className="flex items-center justify-between mb-2">
        <h2 className="text-lg font-semibold text-foreground">Results</h2>
        {data && (
          <div className="flex items-center gap-2">
            {topGraphTarget && (
              <button
                onClick={() => void handleOpenGraph()}
                className={btnCopy}
                title="Open top result in native Code Graph viewer"
              >
                <Network size={14} />
                Open in Graph
              </button>
            )}
            <button onClick={handleToggleExpand} className={btnCopy} title={expanded ? "Collapse all" : "Expand all"}>
              {expanded ? <ChevronsDownUp size={14} /> : <ChevronsUpDown size={14} />}
              {expanded ? "Collapse" : "Expand All"}
            </button>
            <button onClick={handleCopy} className={btnCopy} title="Copy to clipboard">
              {copied ? <Check size={14} className="text-success" /> : <Copy size={14} />}
              {copied ? "Copied" : "Copy"}
            </button>
          </div>
        )}
      </div>
      {graphError && (
        <p className="mb-2 text-xs text-destructive" role="alert">
          {graphError}
        </p>
      )}
      <div ref={scrollRef} className="border border-border rounded-lg bg-muted/30 max-h-[500px] overflow-y-auto">
        {data ? (
          <div className="p-4 text-sm font-mono">
            <JsonView
              data={data}
              shouldExpandNode={expanded ? allExpanded : collapseAllNested}
              style={theme === "dark" ? darkStyles : defaultStyles}
            />
          </div>
        ) : (
          <p className="p-6 text-muted-foreground text-center text-sm">
            Enter a query above to fetch relevant context from your embedded data.
          </p>
        )}
      </div>
    </div>
  );
};

export default RagResultsPanel;
