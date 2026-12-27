import React, { useState, useMemo, useCallback, useEffect, useRef } from "react";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { useLocalUpload } from "@/hooks/use-local-upload";
import { useJobTracking } from "@/hooks/use-job-tracking";
import { cancelWebsiteCrawl, clearWebsiteCache, crawlWebsite, embedWebsite, getMetadataValues } from "@/utils/apicalls";
import PageHead from "@/components/shared/PageHead";
import StepIndicator from "@/components/shared/StepIndicator";

import EmbeddingTypeStep from "@/components/uploadfiles/EmbeddingTypeStep";
import ConfigureCodeStep from "@/components/uploadfiles/ConfigureCodeStep";
import ConfigureDocsStep from "@/components/uploadfiles/ConfigureDocsStep";
import ConfigureWebsiteStep from "@/components/uploadfiles/ConfigureWebsiteStep";
import UploadStep from "@/components/uploadfiles/UploadStep";
import WebsiteProcessingStep from "@/components/uploadfiles/WebsiteProcessingStep";
import JobStatusPanel from "@/components/uploadfiles/JobStatusPanel";
import { alertError } from "@/styles/classes";
import { errorMessage, isBackendReady } from "@/lib/utils";
import { useBackendStatus } from "@/hooks/use-backend-status";
import type { UploadJobEntry } from "@/types/embed";

interface CrawlProgressEvent {
  url: string;
  phase: string;
  found_count: number;
}

const isZipFile = (f: { name: string }) => f.name.toLowerCase().endsWith(".zip");

const urlToGroupName = (raw: string): string => {
  try {
    const u = new URL(raw);
    const path = u.pathname.replace(/\/+$/, "");
    return u.hostname + path;
  } catch {
    return raw || "website";
  }
};

type CollectionType = "codebase" | "general" | "website" | "";

const getStepLabels = (collection: CollectionType) =>
  collection === "website" ? ["Embedding Type", "Configure", "Processing"] : ["Embedding Type", "Configure", "Upload Files"];

const UploadFiles: React.FC = () => {
  const [step, setStep] = useState(1);
  const [collection, setCollection] = useState<CollectionType>("");
  const [groupName, setGroupName] = useState<string>("");
  const [groupMode, setGroupMode] = useState<"existing" | "new">("existing");
  const [groupOptions, setGroupOptions] = useState<string[]>([]);
  const [codeUploadMode, setCodeUploadMode] = useState<"zip" | "individual" | "">("");
  const [filterTestFiles, setFilterTestFiles] = useState<boolean>(true);
  const [codeFilesOnly, setCodeFilesOnly] = useState<boolean>(true);
  const [repoName, setRepoName] = useState<string>("");
  const [repoMode, setRepoMode] = useState<"existing" | "new">("existing");
  const [repoOptions, setRepoOptions] = useState<string[]>([]);
  const [websiteUrl, setWebsiteUrl] = useState<string>("");
  const [websiteDepth, setWebsiteDepth] = useState<number>(1);
  const [websiteSameDomainOnly, setWebsiteSameDomainOnly] = useState<boolean>(true);
  const [websiteRenderJavascript, setWebsiteRenderJavascript] = useState<boolean>(false);
  const [websiteChunkSize, setWebsiteChunkSize] = useState<number>(448);
  const [websiteChunkOverlap, setWebsiteChunkOverlap] = useState<number>(50);
  const [websiteUrls, setWebsiteUrls] = useState<string[]>([]);
  const [websiteCrawlError, setWebsiteCrawlError] = useState<boolean>(false);
  const [websiteEmbedError, setWebsiteEmbedError] = useState<string | null>(null);
  const [websiteCrawling, setWebsiteCrawling] = useState<boolean>(false);
  const [crawlCurrentUrl, setCrawlCurrentUrl] = useState<string | null>(null);
  const [crawlFoundCount, setCrawlFoundCount] = useState(0);
  const [websiteEmbedJobId, setWebsiteEmbedJobId] = useState<string | null>(null);
  const [mixWarning, setMixWarning] = useState("");
  const crawlSessionRef = useRef(0);
  const websiteEmbedJobIdRef = useRef<string | null>(null);
  const backendStatus = useBackendStatus();
  const backendReady = isBackendReady(backendStatus);
  const { activeJobs, completedJobs, trackUploadedJobs, trackQueuedJob } = useJobTracking();

  useEffect(() => {
    return () => {
      if (!websiteEmbedJobIdRef.current) {
        void clearWebsiteCache();
      }
    };
  }, []);

  useEffect(() => {
    let unlisten: UnlistenFn | undefined;
    let cancelled = false;
    void listen<CrawlProgressEvent>("crawl_progress", (ev) => {
      if (cancelled) return;
      const { url, phase, found_count } = ev.payload;
      setCrawlFoundCount(found_count);
      if (phase === "done") {
        setCrawlCurrentUrl(null);
        return;
      }
      if (url) setCrawlCurrentUrl(url);
    }).then((fn) => {
      if (cancelled) fn();
      else unlisten = fn;
    });
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, []);

  const handleUploadSuccess = useCallback(
    (_submittedCount: number, jobs: UploadJobEntry[]) => {
      trackUploadedJobs(jobs);
    },
    [trackUploadedJobs],
  );

  const handleWebsiteSubmit = useCallback(async () => {
    setWebsiteCrawlError(false);
    setWebsiteUrls([]);
    websiteEmbedJobIdRef.current = null;
    setWebsiteEmbedJobId(null);
    setCrawlCurrentUrl(websiteUrl.trim() || null);
    setCrawlFoundCount(0);
    setWebsiteCrawling(true);
    const session = ++crawlSessionRef.current;
    try {
      const res = await crawlWebsite(websiteUrl, websiteDepth, websiteSameDomainOnly, websiteRenderJavascript);
      if (crawlSessionRef.current === session) {
        setWebsiteUrls(res.urls ?? []);
        setStep((s) => (s === 2 ? 3 : s));
      }
    } catch (err) {
      const message = errorMessage(err);
      if (crawlSessionRef.current === session && !message.includes("cancelled")) {
        setWebsiteCrawlError(true);
      }
    } finally {
      if (crawlSessionRef.current === session) setWebsiteCrawling(false);
    }
  }, [websiteUrl, websiteDepth, websiteSameDomainOnly, websiteRenderJavascript]);

  const handleCancelCrawl = useCallback(() => {
    void cancelWebsiteCrawl();
  }, []);

  const handleWebsiteBack = useCallback(() => {
    crawlSessionRef.current += 1;
    if (websiteCrawling) {
      void cancelWebsiteCrawl();
    }
    void clearWebsiteCache();
    setWebsiteCrawling(false);
    setCrawlCurrentUrl(null);
    setCrawlFoundCount(0);
    setStep(1);
  }, [websiteCrawling]);

  const handleStepClick = useCallback((nextStep: number) => {
    if (nextStep < step && websiteCrawling) {
      crawlSessionRef.current += 1;
      void cancelWebsiteCrawl();
      setWebsiteCrawling(false);
      setCrawlCurrentUrl(null);
      setCrawlFoundCount(0);
    }
    if (nextStep < 3 && !websiteEmbedJobIdRef.current) {
      void clearWebsiteCache();
    }
    setStep(nextStep);
  }, [step, websiteCrawling]);

  const handleWebsiteEmbed = useCallback(
    async (urls: string[]) => {
      setWebsiteEmbedError(null);
      try {
        const res = await embedWebsite(urls, urlToGroupName(websiteUrl), websiteRenderJavascript, websiteChunkSize, websiteChunkOverlap);
        const jobId = res.job_id;
        websiteEmbedJobIdRef.current = jobId;
        setWebsiteEmbedJobId(jobId);
        trackQueuedJob({
          job_id: jobId,
          status: "PENDING",
          progress_percentage: 0,
          file_name: urls[0],
          created_at: new Date().toISOString(),
        });
      } catch (err) {
        setWebsiteEmbedError(`Failed to start website embedding: ${errorMessage(err)}`);
      }
    },
    [websiteUrl, websiteRenderJavascript, websiteChunkSize, websiteChunkOverlap, trackQueuedJob],
  );

  // Fetch repo names when codebase is selected
  useEffect(() => {
    if (!backendReady || collection !== "codebase") return;
    getMetadataValues("codebase", "repo_name")
      .then((res) => setRepoOptions(res.values ?? []))
      .catch(() => setRepoOptions([]));
  }, [backendReady, collection]);

  // Fetch group names once per collection change. The mode is read through a
  // ref so typing a new group name does not refetch on every keystroke.
  const groupModeRef = useRef(groupMode);
  useEffect(() => {
    groupModeRef.current = groupMode;
  }, [groupMode]);
  useEffect(() => {
    if (!backendReady || collection !== "general") return;
    getMetadataValues("general", "group")
      .then((res) => {
        const vals: string[] = res.values ?? [];
        if (!vals.includes("default")) vals.unshift("default");
        setGroupOptions(vals);
        if (groupModeRef.current === "existing") {
          setGroupName((prev) => (vals.includes(prev) ? prev : ""));
        }
      })
      .catch(() => setGroupOptions(["default"]));
  }, [backendReady, collection]);

  const uploadProps = useLocalUpload({
    collection: collection === "" ? "general" : collection === "website" ? "general" : collection,
    codeUploadMode,
    repoName,
    groupName,
    filterTestFiles,
    codeFilesOnly,
    maxFiles: 10,
    onSuccess: handleUploadSuccess,
  });

  const { files, setFiles } = uploadProps;

  // Prevent mixing zip and non-zip
  useEffect(() => {
    if (files.length === 0) {
      setMixWarning("");
      return;
    }
    const hasZip = files.some(isZipFile);
    const hasNonZip = files.some((f) => !isZipFile(f));
    if (hasZip && hasNonZip) {
      const firstIsZip = isZipFile(files[0]);
      setFiles(files.filter((f) => isZipFile(f) === firstIsZip));
      setMixWarning("Cannot mix .zip and non-.zip files in the same upload. Conflicting files were removed.");
    } else {
      setMixWarning("");
    }
  }, [files, setFiles]);

  const { disableUpload, disableReason } = useMemo(() => {
    if (!collection) return { disableUpload: true, disableReason: "Select a collection before uploading." };
    if (collection === "codebase" && codeUploadMode === "individual" && !repoName.trim())
      return { disableUpload: true, disableReason: "Enter a repo name before uploading." };
    return { disableUpload: false, disableReason: "" };
  }, [collection, codeUploadMode, repoName]);

  const resetWebsiteState = () => {
    crawlSessionRef.current += 1;
    if (websiteCrawling) {
      void cancelWebsiteCrawl();
    }
    if (!websiteEmbedJobIdRef.current) {
      void clearWebsiteCache();
    }
    setWebsiteUrl("");
    setWebsiteDepth(1);
    setWebsiteSameDomainOnly(true);
    setWebsiteUrls([]);
    setWebsiteCrawlError(false);
    setWebsiteCrawling(false);
    setCrawlCurrentUrl(null);
    setCrawlFoundCount(0);
    websiteEmbedJobIdRef.current = null;
    setWebsiteEmbedJobId(null);
  };

  const handleCollectionSelect = (val: "codebase" | "general" | "website") => {
    setCollection(val);
    setCodeUploadMode("");
    setFilterTestFiles(true);
    setCodeFilesOnly(true);
    if (val !== "codebase") {
      setRepoName("");
      setRepoMode("existing");
    }
    if (val !== "general" && val !== "website") {
      setGroupName("");
      setGroupMode("existing");
    }
    if (val !== "website") resetWebsiteState();
    setStep(2);
  };

  const handleStartAnother = () => {
    setCollection("");
    setGroupName("");
    setGroupMode("existing");
    setCodeUploadMode("");
    setFilterTestFiles(true);
    setCodeFilesOnly(true);
    setRepoName("");
    setRepoMode("existing");
    resetWebsiteState();
    setStep(1);
  };

  const stepLabels = getStepLabels(collection);

  return (
    <div className="rounded-lg border border-border bg-card p-4">
      <PageHead title="Embed Files & Code Repos" description="Upload documents and code repositories for embedding and search." />
      <h1 className="text-2xl font-bold text-foreground mb-1">Upload &amp; Embed Files</h1>

      <StepIndicator current={step} total={3} labels={stepLabels} onStepClick={handleStepClick} />

      <div className="">
        {step === 1 && <EmbeddingTypeStep onSelect={handleCollectionSelect} />}

        {step === 2 && collection === "codebase" && (
          <ConfigureCodeStep
            codeUploadMode={codeUploadMode}
            repoName={repoName}
            repoMode={repoMode}
            repoOptions={repoOptions}
            onSelectZip={() => {
              setCodeUploadMode("zip");
              setRepoName("");
              setRepoMode("existing");
              setStep(3);
            }}
            onSelectIndividual={() => setCodeUploadMode("individual")}
            onRepoChange={(value, mode) => {
              setRepoName(value);
              setRepoMode(mode);
            }}
            onBack={() => {
              setStep(1);
              setCodeUploadMode("");
            }}
            onNext={() => setStep(3)}
          />
        )}

        {step === 2 && collection === "general" && (
          <ConfigureDocsStep
            groupName={groupName}
            groupMode={groupMode}
            groupOptions={groupOptions}
            onGroupChange={(value, mode) => {
              setGroupName(value);
              setGroupMode(mode);
            }}
            onBack={() => setStep(1)}
            onNext={() => setStep(3)}
          />
        )}

        {step === 2 && collection === "website" && (
          <ConfigureWebsiteStep
            websiteUrl={websiteUrl}
            depth={websiteDepth}
            sameDomainOnly={websiteSameDomainOnly}
            renderJavascript={websiteRenderJavascript}
            chunkSize={websiteChunkSize}
            chunkOverlap={websiteChunkOverlap}
            isCrawling={websiteCrawling}
            crawlCurrentUrl={crawlCurrentUrl}
            crawlFoundCount={crawlFoundCount}
            onUrlChange={setWebsiteUrl}
            onDepthChange={setWebsiteDepth}
            onSameDomainChange={setWebsiteSameDomainOnly}
            onRenderJavascriptChange={setWebsiteRenderJavascript}
            onChunkSizeChange={setWebsiteChunkSize}
            onChunkOverlapChange={setWebsiteChunkOverlap}
            onCancelCrawl={handleCancelCrawl}
            onBack={handleWebsiteBack}
            onNext={handleWebsiteSubmit}
          />
        )}

        {step === 3 && collection !== "website" && (
          <UploadStep
            collection={collection}
            codeUploadMode={codeUploadMode}
            repoName={repoName}
            groupName={groupName}
            filterTestFiles={filterTestFiles}
            onFilterTestFilesChange={setFilterTestFiles}
            codeFilesOnly={codeFilesOnly}
            onCodeFilesOnlyChange={setCodeFilesOnly}
            uploadProps={uploadProps}
            disableUpload={disableUpload}
            disableReason={disableReason}
            mixWarning={mixWarning}
            onBack={() => setStep(2)}
          />
        )}

        {step === 3 && collection === "website" && (
          <WebsiteProcessingStep
            websiteUrl={websiteUrl}
            crawledUrls={websiteUrls}
            crawlError={websiteCrawlError}
            embedJobId={websiteEmbedJobId}
            onEmbed={handleWebsiteEmbed}
            onStartAnother={handleStartAnother}
          />
        )}
        {step === 3 && collection === "website" && websiteEmbedError && (
          <div className={`${alertError} mt-4`} role="alert">
            {websiteEmbedError}
          </div>
        )}
      </div>

      <JobStatusPanel processing={uploadProps.loading} activeJobs={activeJobs} completedJobs={completedJobs} />
    </div>
  );
};

export default UploadFiles;
