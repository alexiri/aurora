"use client";

import { ApiError, tracedFetch } from "./client";
import type { components } from "./schema";

export type Attachment = components["schemas"]["Attachment"];

export const ATTACH_MAX_PER_MESSAGE_HINT = "Too many attachments on one message. Remove some and try again.";

export function attachmentUrl(id: string): string {
  return `/v1/attachments/${encodeURIComponent(id)}/content`;
}

/** Only raster images get a thumbnail, and only via an <img> of the download URL (never SVG/HTML). */
export function canThumbnail(contentType: string | null | undefined): boolean {
  const t = (contentType ?? "").toLowerCase().split(";")[0].trim();
  return t.startsWith("image/") && t !== "image/svg+xml";
}

export function formatBytes(n: number): string {
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KiB`;
  if (n < 1024 ** 3) return `${(n / 1024 / 1024).toFixed(1)} MiB`;
  if (n < 1024 ** 4) return `${(n / 1024 ** 3).toFixed(1)} GiB`;
  return `${(n / 1024 ** 4).toFixed(1)} TiB`;
}

/**
 * The name and size of an attachment the transcript only knows by id (a person's message lists ids): a HEAD of the
 * content route, whose `Content-Disposition` (C-30) carries the stored filename. Nothing is rendered from the bytes.
 */
export async function fetchAttachmentFacts(id: string): Promise<{ filename: string | null; size: number | null; contentType: string | null }> {
  const res = await fetch(attachmentUrl(id), { method: "HEAD", credentials: "same-origin" });
  if (!res.ok) return { filename: null, size: null, contentType: null };
  const disposition = res.headers.get("content-disposition") ?? "";
  const filename = /filename\*?=(?:UTF-8'')?"?([^";]+)"?/i.exec(disposition)?.[1];
  const length = Number(res.headers.get("content-length"));
  return {
    filename: filename ? decodeURIComponent(filename) : null,
    size: Number.isFinite(length) && length > 0 ? length : null,
    // (chat-10) A person's message lists ids only, so the type comes from here: without it an image stayed a generic card.
    contentType: res.headers.get("content-type"),
  };
}

const RASTER_BY_EXTENSION: Record<string, string> = { png: "image/png", jpg: "image/jpeg", jpeg: "image/jpeg", gif: "image/gif", webp: "image/webp" };

/**
 * The type to decide a thumbnail with: the declared one, unless it is missing or the generic `application/octet-stream`
 * (an upload without a type), then the name's extension for the raster types the browser shows.
 */
export function effectiveContentType(contentType: string | null | undefined, filename: string | null | undefined): string | undefined {
  const t = (contentType ?? "").toLowerCase().split(";")[0].trim();
  if (t && t !== "application/octet-stream") return t;
  const ext = (filename ?? "").split(".").pop()?.toLowerCase() ?? "";
  return RASTER_BY_EXTENSION[ext] ?? (t || undefined);
}

/** Multipart upload (`file` field). Typed with the generated `Attachment`; the browser sets the boundary. */
export async function uploadAttachment(conversationId: string, file: File): Promise<Attachment> {
  const form = new FormData();
  form.append("file", file);
  const res = await tracedFetch("/v1/conversations/{id}/attachments", `/v1/conversations/${encodeURIComponent(conversationId)}/attachments`, {
    method: "POST",
    credentials: "same-origin",
    body: form,
  });
  const body: unknown = await res.json().catch(() => null);
  if (!res.ok) throw ApiError.fromBody(body, res.status);
  return body as Attachment;
}

export function uploadErrorMessage(err: unknown): string {
  if (err instanceof ApiError) {
    if (err.status === 413 || err.code === "payload_too_large") return "That file is too large to attach (limit 10 MiB).";
    if (err.code === "too_many_attachments") return ATTACH_MAX_PER_MESSAGE_HINT;
    if (err.code === "attachment_quota_exceeded")
      return "Your organization's attachment storage is full. Ask an organization admin to free up space (Storage page) or raise the limit.";
    return err.message || "Upload failed.";
  }
  return "Upload failed. Check your connection and try again.";
}
