// Copyright 2024 the JSR authors. All rights reserved. MIT license.
import { useSignal } from "@preact/signals";

interface StagedFile {
  path: string;
  size: number;
  checksum: string | null;
}

const MAX_PREVIEW_SIZE = 1024 * 1024;

export default function StagedFiles(
  { base, files }: { base: string; files: StagedFile[] },
) {
  const open = useSignal<string | null>(null);
  const content = useSignal<string | null>(null);
  const error = useSignal<string | null>(null);

  async function toggle(file: StagedFile) {
    if (open.value === file.path) {
      open.value = null;
      return;
    }
    open.value = file.path;
    content.value = null;
    error.value = null;
    if (file.size > MAX_PREVIEW_SIZE) {
      error.value = "This file is too large to preview.";
      return;
    }
    try {
      const res = await fetch(`${base}${file.path}`);
      if (!res.ok) throw new Error(`${res.status} ${res.statusText}`);
      content.value = await res.text();
    } catch (err) {
      error.value = `Failed to load the file: ${
        err instanceof Error ? err.message : String(err)
      }`;
    }
  }

  return (
    <ul class="divide-y divide-jsr-gray-200 dark:divide-jsr-gray-800 border-1.5 border-jsr-gray-200 dark:border-jsr-gray-800 rounded-lg overflow-hidden">
      {files.map((file) => (
        <li key={file.path}>
          <button
            type="button"
            class="w-full flex justify-between gap-4 px-4 py-2 text-left hover:bg-jsr-gray-50 dark:hover:bg-jsr-gray-900"
            aria-expanded={open.value === file.path}
            onClick={() => toggle(file)}
          >
            <span class="font-mono text-sm break-all">{file.path}</span>
            <span class="text-secondary text-sm shrink-0">
              {formatSize(file.size)}
            </span>
          </button>
          {open.value === file.path && (
            <div class="px-4 pb-4">
              {error.value
                ? <p class="text-red-600 text-sm">{error.value}</p>
                : content.value === null
                ? <p class="text-secondary text-sm">Loading…</p>
                : (
                  <pre class="text-sm overflow-x-auto max-h-[32rem] p-3 rounded bg-jsr-gray-50 dark:bg-jsr-gray-900">
                    <code>{content.value}</code>
                  </pre>
                )}
            </div>
          )}
        </li>
      ))}
    </ul>
  );
}

function formatSize(size: number): string {
  if (size < 1024) return `${size} B`;
  if (size < 1024 * 1024) return `${(size / 1024).toFixed(1)} KB`;
  return `${(size / 1024 / 1024).toFixed(1)} MB`;
}
