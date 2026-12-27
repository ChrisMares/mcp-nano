import { clsx, type ClassValue } from "clsx"
import { twMerge } from "tailwind-merge"
import type { BackendStatus } from "@/types/api"

export function cn(...inputs: ClassValue[]) {
  return twMerge(clsx(inputs))
}

export function errorMessage(err: unknown, fallback?: string): string {
  if (err instanceof Error) return err.message
  if (typeof err === "string") return err
  return fallback ?? String(err)
}

export type DeviceKind = "gpu" | "fallback" | "cpu"

export function classifyDevice(device: string | null | undefined): DeviceKind {
  if (!device) return "cpu"
  const normalized = device.toLowerCase()
  if (normalized.includes("fallback")) return "fallback"
  if (
    normalized.includes("cuda") ||
    normalized.includes("directml") ||
    normalized.includes("gpu")
  ) {
    return "gpu"
  }
  return "cpu"
}

export function isBackendReady(status: BackendStatus | null | undefined): boolean {
  return !!status?.qdrant_ready && !!status?.db_ready
}
