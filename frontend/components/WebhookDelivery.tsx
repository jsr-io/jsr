// Copyright 2024 the JSR authors. All rights reserved. MIT license.
import type { ComponentChildren, JSX } from "preact";
import twas from "twas";
import TbAlertCircle from "tb-icons/TbAlertCircle";
import TbArrowLeft from "tb-icons/TbArrowLeft";
import TbCheck from "tb-icons/TbCheck";
import TbClockHour3 from "tb-icons/TbClockHour3";
import TbRefresh from "tb-icons/TbRefresh";
import type {
  WebhookDelivery,
  WebhookDeliveryStatus,
  WebhookEndpoint,
} from "../utils/api_types.ts";
import { WEBHOOK_EVENTS } from "../islands/WebhookEdit.tsx";
import { CopyButton } from "../islands/CopyButton.tsx";

const MAX_ATTEMPTS = 4;

function statusStyle(
  status: WebhookDeliveryStatus,
): { label: string; color: string; icon: JSX.Element } {
  switch (status) {
    case "pending":
      return {
        label: "Pending",
        color: "bg-blue-400 dark:bg-blue-600",
        icon: <TbClockHour3 class="text-white" />,
      };
    case "retrying":
      return {
        label: "Retrying",
        color: "bg-orange-400 dark:bg-orange-600",
        icon: <TbRefresh class="text-white" />,
      };
    case "success":
      return {
        label: "Delivered",
        color: "bg-green-400 dark:bg-green-600",
        icon: <TbCheck class="text-white" />,
      };
    case "failure":
      return {
        label: "Failed",
        color: "bg-red-500 dark:bg-red-600",
        icon: <TbAlertCircle class="text-white" />,
      };
  }
}

export function WebhookDelivery(
  { delivery, webhook, backHref, actions }: {
    delivery: WebhookDelivery;
    webhook: WebhookEndpoint;
    backHref: string;
    actions: ComponentChildren;
  },
) {
  const event = WEBHOOK_EVENTS.find((e) => e.id === delivery.event);
  const status = statusStyle(delivery.status);
  const code = delivery.responseHttpCode;
  const updatedAt = new Date(delivery.updatedAt);

  return (
    <div class="mt-8">
      <a href={backHref} class="link inline-flex items-center gap-1 text-sm">
        <TbArrowLeft class="size-4" />
        {webhook.description || webhook.url}
      </a>

      <div class="flex flex-wrap items-center justify-between gap-4 mt-4">
        <div class="flex items-center gap-3 min-w-0">
          <div class={`${status.color} rounded-full p-1 shrink-0`}>
            {status.icon}
          </div>
          <h2 class="text-lg sm:text-xl font-semibold truncate">
            {event?.name ?? delivery.event}
          </h2>
        </div>
        {actions}
      </div>

      <dl class="flex flex-wrap gap-x-10 gap-y-4 mt-6">
        <Meta label="Status">{status.label}</Meta>
        <Meta label="Response">
          {code
            ? (
              <span
                class={code >= 200 && code <= 299
                  ? "text-green-700 dark:text-green-400"
                  : "text-red-600 dark:text-red-400"}
              >
                HTTP {code}
              </span>
            )
            : delivery.error
            ? "No response"
            : "—"}
        </Meta>
        <Meta label="Attempts">
          {delivery.attempts} of {MAX_ATTEMPTS}
        </Meta>
        <Meta label="Last updated">
          <span title={updatedAt.toISOString()}>
            {twas(updatedAt.getTime())}
          </span>
        </Meta>
        <Meta label="Delivery ID">
          <code class="text-sm">{delivery.id}</code>
        </Meta>
      </dl>

      <section class="border-t pt-8 mt-8 space-y-6">
        <div>
          <h2 class="text-lg sm:text-xl font-semibold">Request</h2>
          <p class="text-sm mt-1 break-all">
            <span class="font-semibold">POST</span> <code>{webhook.url}</code>
          </p>
        </div>

        {delivery.requestHeaders && (
          <Headers headers={delivery.requestHeaders} />
        )}

        {delivery.requestBody && (
          <CodeBlock
            label="Payload"
            text={JSON.stringify(delivery.requestBody, null, 2)}
          />
        )}
      </section>

      <section class="border-t pt-8 mt-12 space-y-6">
        <h2 class="text-lg sm:text-xl font-semibold">Response</h2>

        {delivery.error && (
          <div class="rounded border-1.5 border-red-600 bg-red-50 dark:bg-red-950 px-4 py-3">
            <div class="font-semibold text-red-700 dark:text-red-300">
              The request could not be completed
            </div>
            <p class="mt-1 text-sm break-all">{delivery.error}</p>
          </div>
        )}

        {delivery.responseHeaders &&
          Object.keys(delivery.responseHeaders).length > 0 && (
          <Headers headers={delivery.responseHeaders} />
        )}

        {delivery.responseBody && (
          <CodeBlock label="Body" text={delivery.responseBody} />
        )}

        {!delivery.error && !delivery.responseHeaders &&
          !delivery.responseBody && (
          <p class="text-sm">
            No response has been recorded for this delivery yet.
          </p>
        )}
      </section>
    </div>
  );
}

function Meta(
  { label, children }: { label: string; children: ComponentChildren },
) {
  return (
    <div>
      <dt class="text-sm font-semibold">{label}</dt>
      <dd class="mt-0.5">{children}</dd>
    </div>
  );
}

function Headers({ headers }: { headers: Record<string, string[]> }) {
  const rows = Object.entries(headers)
    .flatMap(([name, values]) => values.map((value) => [name, value]))
    .sort(([a], [b]) => a.localeCompare(b));

  return (
    <div class="ring-1 ring-jsr-cyan-100 dark:ring-jsr-cyan-900 rounded overflow-hidden">
      <div class="px-5 py-3 border-b border-jsr-cyan-100 dark:border-jsr-cyan-900 bg-jsr-cyan-50 dark:bg-jsr-cyan-950 leading-none">
        <span class="font-semibold">Headers</span>
      </div>
      <dl class="divide-y divide-jsr-cyan-50 dark:divide-jsr-cyan-950 text-sm">
        {rows.map(([name, value]) => (
          <div class="grid grid-cols-1 sm:grid-cols-[14rem_1fr] gap-x-4 gap-y-0.5 px-5 py-2">
            <dt class="font-mono font-semibold">{name}</dt>
            <dd class="font-mono break-all">{value}</dd>
          </div>
        ))}
      </dl>
    </div>
  );
}

function CodeBlock({ label, text }: { label: string; text: string }) {
  return (
    <div>
      <div class="-mb-2 flex items-center gap-1">
        <div class="bg-jsr-gray-700 dark:bg-jsr-gray-900 text-white rounded-t font-mono text-sm px-2 py-0.5 inline-block select-none">
          {label}
        </div>
        <CopyButton text={text} title={`Copy ${label.toLowerCase()}`} />
      </div>
      <pre class="bg-slate-900 dark:bg-slate-800 text-white rounded-lg rounded-tl-none p-4 mt-2 w-full max-w-full overflow-auto text-sm">
        <code>{text}</code>
      </pre>
    </div>
  );
}
