import { useCallback, useEffect, useRef, useState } from "react";
import { getActiveJobs } from "@/utils/apicalls";
import { useJobEvents, type JobProgressEvent } from "@/hooks/use-job-events";
import type { EmbedJob, UploadJobEntry } from "@/types/embed";

const TERMINAL_STATUSES = new Set(["COMPLETED", "FINISHED", "FAILED", "CANCELLED"]);

const isTerminalStatus = (status: string) => TERMINAL_STATUSES.has(status.toUpperCase());

const statusRank = (status: string) => {
  const normalized = status.toUpperCase();
  if (isTerminalStatus(normalized)) return 2;
  if (normalized === "RUNNING") return 1;
  return 0;
};

const progressOf = (job: EmbedJob) => job.progress_percentage ?? 0;

/** Prefer the more advanced of two observations of the same job. */
const mergeJobs = (existing: EmbedJob, incoming: EmbedJob): EmbedJob => {
  const existingRank = statusRank(existing.status);
  const incomingRank = statusRank(incoming.status);
  const incomingWins =
    incomingRank !== existingRank
      ? incomingRank > existingRank
      : progressOf(incoming) > progressOf(existing);
  const primary = incomingWins ? incoming : existing;
  const secondary = incomingWins ? existing : incoming;
  return {
    ...secondary,
    ...primary,
    status: primary.status,
    progress_percentage: Math.max(progressOf(existing), progressOf(incoming)),
    file_name: primary.file_name ?? secondary.file_name ?? null,
    message: primary.message ?? secondary.message ?? null,
    created_at: primary.created_at ?? secondary.created_at ?? null,
  };
};

const mergeJobFromEvent = (
  prev: EmbedJob | undefined,
  e: JobProgressEvent,
  status: string,
): EmbedJob => ({
  job_id: e.job_id,
  status: prev && statusRank(prev.status) > statusRank(status) ? prev.status : status,
  progress_percentage: Math.max(e.percentage ?? 0, prev?.progress_percentage ?? 0),
  file_name: e.file_name ?? prev?.file_name ?? null,
  created_at: prev?.created_at ?? new Date().toISOString(),
  message: e.message ?? prev?.message ?? null,
});

/**
 * Tracks embedding jobs across the app: seeds from `get_active_jobs`, then
 * follows the worker's `job_queued` / `job_progress` / `job_finished` /
 * `job_failed` Tauri events. Active jobs move to `completedJobs` on their
 * terminal event.
 */
export function useJobTracking() {
  const [activeJobs, setActiveJobs] = useState<EmbedJob[]>([]);
  const [completedJobs, setCompletedJobs] = useState<EmbedJob[]>([]);
  const trackedJobsRef = useRef<Map<string, EmbedJob>>(new Map());
  const completedIdsRef = useRef<Set<string>>(new Set());

  useEffect(() => {
    let cancelled = false;
    const fetchInitial = async () => {
      try {
        const res = await getActiveJobs();
        if (cancelled) return;
        const snapshotJobs: EmbedJob[] = (res.jobs ?? []).map((j) => ({
          job_id: j.job_id,
          status: j.status,
          progress_percentage: j.progress_percentage,
          file_name: j.file_name,
          created_at: j.created_at,
          message: null,
        }));
        const terminalSnapshots: EmbedJob[] = [];
        for (const snapshot of snapshotJobs) {
          if (completedIdsRef.current.has(snapshot.job_id)) continue;
          if (isTerminalStatus(snapshot.status)) {
            completedIdsRef.current.add(snapshot.job_id);
            trackedJobsRef.current.delete(snapshot.job_id);
            terminalSnapshots.push(snapshot);
            continue;
          }
          const live = trackedJobsRef.current.get(snapshot.job_id);
          trackedJobsRef.current.set(
            snapshot.job_id,
            live ? mergeJobs(live, snapshot) : snapshot,
          );
        }
        setActiveJobs(Array.from(trackedJobsRef.current.values()));
        if (terminalSnapshots.length > 0) {
          setCompletedJobs((prev) => {
            const knownIds = new Set(prev.map((j) => j.job_id));
            const additions = terminalSnapshots.filter((j) => !knownIds.has(j.job_id));
            return additions.length > 0 ? [...prev, ...additions] : prev;
          });
        }
      } catch {
        // sidecars may not be ready yet
      }
    };
    void fetchInitial();
    return () => {
      cancelled = true;
    };
  }, []);

  const upsertActive = useCallback((job: EmbedJob) => {
    if (completedIdsRef.current.has(job.job_id)) return;
    trackedJobsRef.current.set(job.job_id, job);
    setActiveJobs((prev) => {
      const idx = prev.findIndex((j) => j.job_id === job.job_id);
      if (idx < 0) return [...prev, job];
      const next = [...prev];
      next[idx] = job;
      return next;
    });
  }, []);

  const handleTerminal = useCallback((e: JobProgressEvent, status: "COMPLETED" | "FAILED" | "CANCELLED") => {
    const alreadyCompleted = completedIdsRef.current.has(e.job_id);
    const prev = trackedJobsRef.current.get(e.job_id);
    trackedJobsRef.current.delete(e.job_id);
    setActiveJobs((prevJobs) => prevJobs.filter((j) => j.job_id !== e.job_id));
    if (alreadyCompleted) return;
    completedIdsRef.current.add(e.job_id);
    const done = mergeJobFromEvent(prev, e, status);
    done.progress_percentage = 100;
    setCompletedJobs((prevDone) => {
      if (prevDone.find((j) => j.job_id === e.job_id)) return prevDone;
      return [...prevDone, done];
    });
  }, []);

  useJobEvents({
    onQueued: (e) => {
      if (completedIdsRef.current.has(e.job_id)) return;
      upsertActive(mergeJobFromEvent(trackedJobsRef.current.get(e.job_id), e, e.status ?? "PENDING"));
    },
    onProgress: (e) => {
      if (completedIdsRef.current.has(e.job_id)) return;
      const prev = trackedJobsRef.current.get(e.job_id);
      const next = mergeJobFromEvent(prev, e, e.status ?? "RUNNING");
      if (
        prev &&
        prev.progress_percentage === next.progress_percentage &&
        prev.status === next.status &&
        prev.message === next.message &&
        prev.file_name === next.file_name
      ) {
        return;
      }
      upsertActive(next);
    },
    onFinished: (e) => handleTerminal(e, "COMPLETED"),
    onFailed: (e) => handleTerminal(e, "FAILED"),
    onCancelled: (e) => handleTerminal(e, "CANCELLED"),
  });

  /** Register jobs returned by an upload command (already PENDING server-side). */
  const trackUploadedJobs = useCallback((jobs: UploadJobEntry[]) => {
    for (const entry of jobs) {
      if (completedIdsRef.current.has(entry.job_id)) continue;
      if (isTerminalStatus(entry.status || "PENDING")) {
        completedIdsRef.current.add(entry.job_id);
        trackedJobsRef.current.delete(entry.job_id);
        continue;
      }
      const existing = trackedJobsRef.current.get(entry.job_id);
      const incoming: EmbedJob = {
        job_id: entry.job_id,
        status: entry.status || "PENDING",
        progress_percentage: 0,
        file_name: entry.filename,
        created_at: new Date().toISOString(),
        message: "Queued",
      };
      trackedJobsRef.current.set(
        entry.job_id,
        existing ? mergeJobs(existing, incoming) : incoming,
      );
    }
    setActiveJobs(Array.from(trackedJobsRef.current.values()));
  }, []);

  /** Register a single freshly queued job (e.g. website embed). */
  const trackQueuedJob = useCallback((job: EmbedJob) => {
    if (completedIdsRef.current.has(job.job_id)) return;
    const existing = trackedJobsRef.current.get(job.job_id);
    const next = existing ? mergeJobs(existing, job) : job;
    trackedJobsRef.current.set(job.job_id, next);
    setActiveJobs((prev) => {
      const idx = prev.findIndex((j) => j.job_id === job.job_id);
      if (idx < 0) return [...prev, next];
      const copy = [...prev];
      copy[idx] = next;
      return copy;
    });
  }, []);

  return { activeJobs, completedJobs, trackUploadedJobs, trackQueuedJob };
}
