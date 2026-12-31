// Copyright 2024 the JSR authors. All rights reserved. MIT license.
import type {
  Package,
  PackageDownloads,
  PackageVersionWithUser,
} from "../../../utils/api_types.ts";
import TbBrandGithub from "tb-icons/TbBrandGithub";
import { RuntimeCompatIndicator } from "../../../components/RuntimeCompatIndicator.tsx";
import { getScoreTextColorClass } from "../../../utils/score_ring_color.ts";
import TbAlertTriangleFilled from "tb-icons/TbAlertTriangleFilled";
import TbExternalLink from "tb-icons/TbExternalLink";
import TbRosetteDiscountCheck from "tb-icons/TbRosetteDiscountCheck";
import { Tooltip } from "../../../components/Tooltip.tsx";
import {
  getSourceProvider,
  PROVIDER_DISPLAY,
} from "../../../utils/source_repository.ts";
import twas from "twas";
import { greaterThan } from "@std/semver";
import { parseVersion } from "../../../utils/semver.ts";
import { DownloadWidget } from "../(_islands)/DownloadWidget.tsx";
import {
  collectX,
  hasCompletedWeekData,
  normalize,
} from "../(_islands)/DownloadChart.tsx";

interface PackageHeaderProps {
  package: Package;
  selectedVersion?: PackageVersionWithUser;
  downloads: PackageDownloads | null;
}

export function PackageHeader({
  package: pkg,
  selectedVersion,
  downloads,
}: PackageHeaderProps) {
  const selectedVersionSemver = selectedVersion &&
    parseVersion(selectedVersion.version);
  const isPrerelease = !!(selectedVersionSemver &&
    selectedVersionSemver.prerelease &&
    selectedVersionSemver.prerelease.length !== 0);
  const isNewerPrerelease = isPrerelease &&
    (pkg.latestVersion === null ||
      greaterThan(selectedVersionSemver!, parseVersion(pkg.latestVersion)));

  // Calculate weekly downloads for mobile display (drop incomplete current week)
  const hasDownloads = downloads !== null &&
    hasCompletedWeekData(downloads.total);
  let weeklyDownloads: number | null = null;
  if (downloads !== null && hasDownloads) {
    const xValues = collectX(downloads.total, "weekly");
    const data = normalize(downloads.total, xValues, "weekly").slice(0, -1);
    weeklyDownloads = data.length > 0 ? data[data.length - 1][1] : null;
  }

  return (
    <div class="space-y-6">
      {pkg.isArchived && (
        <div class="rounded border border-red-300 dark:border-red-700 bg-red-100 dark:bg-red-900/50 flex items-center justify-center p-4 dark:text-white">
          This package has been archived, and as such it is read-only.
        </div>
      )}

      {selectedVersion && pkg.latestVersion &&
        pkg.latestVersion !== selectedVersion.version && (
        <div class="border border-jsr-yellow-500 dark:border-jsr-yellow-700 bg-jsr-yellow-50 dark:bg-jsr-yellow-900/30 rounded py-3 px-4 md:text-center dark:text-gray-200">
          <div class="flex items-center justify-between max-md:flex-col gap-4 md:gap-2">
            <div class="text-sm md:text-base flex items-center justify-center gap-4 md:gap-2">
              <TbAlertTriangleFilled class="text-jsr-yellow-400 flex-none" />
              <span class="font-medium">
                This release {selectedVersion.yanked
                  ? (
                    <>
                      was yanked — the latest version of @{pkg
                        .scope}/{pkg.name} is {pkg.latestVersion}.
                    </>
                  )
                  : isNewerPrerelease
                  ? (
                    <>
                      is a pre-release — the latest non-prerelease version of
                      @{pkg.scope}/{pkg.name} is {pkg.latestVersion}.
                    </>
                  )
                  : (selectedVersion.newerVersionsCount ?? 0) > 0
                  ? (
                    <>
                      <span class="bold">
                        is {selectedVersion.newerVersionsCount!}{" "}
                        version{selectedVersion.newerVersionsCount! !== 1 &&
                          "s"} behind {pkg.latestVersion}
                      </span>{" "}
                      — the latest version of @{pkg.scope}/{pkg.name}.
                    </>
                  )
                  : (
                    <>
                      is not the latest version — the latest version of @{pkg
                        .scope}/{pkg.name} is {pkg.latestVersion}.
                    </>
                  )}
              </span>
            </div>
            <div class="flex gap-4 max-md:w-full max-md:text-center">
              <a
                class="max-md:flex-1 max-md:block button-sm button-primary whitespace-nowrap"
                href={`/@${pkg.scope}/${pkg.name}`}
              >
                Jump to {isNewerPrerelease ? "this version " : "latest"}
              </a>
            </div>
          </div>
        </div>
      )}

      <div class="flex flex-col flex-wrap md:flex-row items-start justify-between gap-6 min-h-24">
        <div class="shrink">
          <div class="flex flex-row gap-x-3 gap-y-2 flex-wrap md:items-center mb-2">
            <h1 class="text-2xl md:text-3xl flex flex-wrap items-center font-sans gap-x-2">
              <div class="flex items-baseline gap-x-1">
                <span>
                  <a
                    href={`/@${pkg.scope}`}
                    class="jsr-link font-bold pr-1 no-underline"
                    aria-label={`Scope: @${pkg.scope}`}
                  >
                    @{pkg.scope}
                  </a>/<a
                    href={`/@${pkg.scope}/${pkg.name}`}
                    class="jsr-link font-bold no-underline"
                    aria-label={`Package: ${pkg.name}`}
                  >
                    {pkg.name}
                  </a>
                </span>

                {selectedVersion &&
                  (
                    <span
                      class="text-lg md:text-[0.75em] font-bold"
                      aria-label={`Version: ${selectedVersion.version}`}
                    >
                      <span class="relative text-[0.80em] -top-[0.175em] font-extrabold">
                        @
                      </span>
                      {selectedVersion.version}
                    </span>
                  )}
              </div>

              {selectedVersion?.rekorLogId && (
                <Tooltip
                  tooltip={`Built and signed on ${
                    PROVIDER_DISPLAY[getSourceProvider(pkg) ?? "github"].label
                  }`}
                >
                  <TbRosetteDiscountCheck class="stroke-green-500 size-6" />
                </Tooltip>
              )}
            </h1>

            <div class="flex items-center gap-2">
              {selectedVersion &&
                pkg.latestVersion === selectedVersion?.version && (
                <div class="chip bg-jsr-yellow-400 dark:text-jsr-gray-800 select-none">
                  latest
                </div>
              )}

              {isPrerelease && (
                <div class="chip bg-jsr-cyan-200 dark:bg-jsr-cyan-950 select-none">
                  pre-release
                </div>
              )}

              {selectedVersion?.yanked && (
                <div class="chip bg-red-500 text-white select-none">
                  yanked
                </div>
              )}

              {pkg.githubRepository && (
                <a
                  class="chip bg-jsr-gray-100 dark:bg-jsr-gray-900 inline-flex! items-center gap-1 select-none"
                  href={`https://github.com/${pkg.githubRepository.owner}/${pkg.githubRepository.name}`}
                  target="_blank"
                  rel="noopener noreferrer"
                  aria-label="GitHub repository"
                >
                  <TbBrandGithub
                    class="text-black dark:text-white size-4!"
                    aria-hidden
                  />
                  <span>
                    {pkg.githubRepository.owner}/{pkg.githubRepository.name}
                  </span>
                  <TbExternalLink strokeWidth="2.25" class="size-4" />
                </a>
              )}
            </div>
          </div>

          {/* Subheader metadata - all on one line */}
          <div class="flex items-center gap-3 flex-wrap text-sm text-secondary mb-4">
            <div class="flex items-center gap-1.5">
              <span class="font-semibold">Works with</span>
              <RuntimeCompatIndicator
                runtimeCompat={pkg.runtimeCompat}
              />
            </div>
            {pkg.score !== null && (
              <>
                <span class="text-gray-300 dark:text-gray-600">•</span>
                <a
                  href={`/@${pkg.scope}/${pkg.name}/score`}
                  class="flex items-center gap-1.5 hover:underline"
                >
                  <span class="font-semibold">JSR Score</span>
                  <span
                    class={`font-bold ${getScoreTextColorClass(pkg.score)}`}
                  >
                    {pkg.score}%
                  </span>
                </a>
              </>
            )}
            {selectedVersion?.license && (
              <>
                <span class="text-gray-300 dark:text-gray-600">•</span>
                <div class="flex items-center gap-1.5">
                  <span class="font-semibold">License</span>
                  <div>
                    {selectedVersion.license}
                  </div>
                </div>
              </>
            )}
            {weeklyDownloads !== null && (
              <>
                <span class="text-gray-300 dark:text-gray-600 md:hidden">
                  •
                </span>
                <div class="md:hidden flex items-center gap-1.5">
                  <span class="font-semibold">Downloads</span>
                  <span>
                    {weeklyDownloads.toLocaleString()}/wk
                  </span>
                </div>
              </>
            )}
            {selectedVersion?.createdAt && (
              <>
                <span class="text-gray-300 dark:text-gray-600">•</span>
                <div class="flex items-center gap-1.5">
                  <span class="font-semibold">Published</span>
                  <span
                    title={new Date(selectedVersion.createdAt).toISOString()
                      .slice(0, 10)}
                  >
                    {twas(new Date(selectedVersion.createdAt).getTime())}{" "}
                    ({selectedVersion.version})
                  </span>
                </div>
              </>
            )}
          </div>

          {pkg.description && (
            <p class="text-secondary text-base max-w-3xl mb-6 break-words">
              {pkg.description}
            </p>
          )}
        </div>

        {/* Right column - Downloads only */}
        <div class="hidden md:flex flex-none md:items-end flex-col text-right md:ml-auto">
          {hasDownloads && downloads !== null && (
            <DownloadWidget
              downloads={downloads.total}
              scope={pkg.scope}
              pkg={pkg.name}
            />
          )}
        </div>
      </div>
    </div>
  );
}
