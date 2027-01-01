import {
  AllSymbolsCtx,
  BreadcrumbsCtx,
  ModuleDocCtx,
  SymbolGroupCtx,
  ToCCtx,
} from "@deno/doc/html-types";

// Copyright 2024 the JSR authors. All rights reserved. MIT license.
export interface User {
  id: string;
  name: string;
  githubId: number | null;
  gitlabId: number | null;
  avatarUrl: string;
  updatedAt: string;
  createdAt: string;
}

export interface FullUser extends User {
  email: string | null;
  isStaff: boolean;
  isBlocked: boolean;
  deletionHold: boolean;
  scopeUsage: number;
  scopeLimit: number | null;
  inviteCount: number;
  newerTicketMessagesCount: number;
}

export interface Scope {
  scope: string;
  description: string | null;
  publishApproval: PublishApprovalPolicy | null;
  updatedAt: string;
  createdAt: string;
}

export interface FullScope extends Scope {
  creator: User;
  quotas: ScopeQuota;
  ghActionsVerifyActor: boolean;
  requirePublishingFromCI: boolean;
}

export type PublishApprovers = "admins" | "members";

export interface PublishApprovalPolicy {
  count: number;
  approvers: PublishApprovers;
  excludeAuthor?: boolean;
}

export type PackagePublishApproval = PublishApprovalPolicy | {
  required: false;
};

export interface TaskApprovalPolicy {
  count: number;
  approvers: PublishApprovers;
  excludeAuthor: boolean;
  source: "package" | "scope";
}

export interface ScopeQuota {
  packageUsage: number;
  packageLimit: number;
  newPackagePerWeekUsage: number;
  newPackagePerWeekLimit: number;
  publishAttemptsPerWeekUsage: number;
  publishAttemptsPerWeekLimit: number;
}

export interface ScopeMember {
  scope: string;
  user: User;
  isAdmin: boolean;
  updatedAt: string;
  createdAt: string;
}

export interface NotificationSettings {
  publishNotifications: boolean;
  scopes: {
    scope: string;
    publishNotifications: boolean;
  }[];
}

export interface ScopeInvite {
  scope: string;
  targetUser: User;
  requestingUser: User;
  updatedAt: string;
  createdAt: string;
}

export type PublishingTaskStatus =
  | "pending"
  | "processing"
  | "processed"
  | "staged"
  | "success"
  | "failure"
  | "rejected";

export interface PublishingTask {
  id: string;
  status: PublishingTaskStatus;
  error: { code: string; message: string } | null;
  user: User | null;
  packageScope: string;
  packageName: string;
  packageVersion: string;
  approvalPolicy: TaskApprovalPolicy | null;
  tarballHash: string | null;
  stagedAt: string | null;
  createdAt: string;
  updatedAt: string;
}

export interface PublishApproval {
  user: User;
  decision: "approve" | "reject";
  tarballHash: string;
  eligible: boolean;
  createdAt: string;
  updatedAt: string;
}

export interface PublishApprovals {
  task: PublishingTask;
  decisions: PublishApproval[];
  files: { path: string; size: number; checksum: string | null }[];
  hasProvenance: boolean;
  canDecide: boolean;
  canDiscard: boolean;
}

export interface GithubRepository {
  id: number;
  owner: string;
  name: string;
  updatedAt: string;
  createdAt: string;
}

export interface RuntimeCompat {
  browser?: boolean;
  deno?: boolean;
  node?: boolean;
  workerd?: boolean;
  bun?: boolean;
}

export interface PackageScore {
  hasReadme: boolean;
  hasReadmeExamples: boolean;
  allEntrypointsDocs: boolean;
  entrypointsWithoutDocs: string[];
  percentageDocumentedSymbols: number;
  allFastCheck: boolean;
  hasProvenance: boolean;

  // package specific
  hasDescription: boolean;
  atLeastOneRuntimeCompatible: boolean;
  multipleRuntimesCompatible: boolean;

  total: number;
}

export interface Package {
  scope: string;
  name: string;
  description: string;
  githubRepository: GithubRepository | null;
  runtimeCompat: RuntimeCompat;
  updatedAt: string;
  createdAt: string;
  versionCount: number;
  dependencyCount: number;
  dependentCount: number;
  score: number | null;
  latestVersion: string | null;
  whenFeatured: string | null;
  isArchived: boolean;
  readmeSource: ReadmeSource;
  publishApproval: PackagePublishApproval | null;
  /** Null for packages with no published version, and for packages whose
   * latest version predates this count being recorded. */
  symbolCount: number | null;
}

export type ReadmeSource = "readme" | "jsdoc";

export interface PackageVersion {
  scope: string;
  package: string;
  version: string;
  yanked: boolean;
  usesNpm: boolean;
  newerVersionsCount: number | null;
  rekorLogId: string | null;
  license: string | null;
  readmePath: string;
  updatedAt: string;
  createdAt: string;
  /** Null for versions published before this count was recorded. */
  symbolCount: number | null;
}

export interface PackageVersionWithUser extends PackageVersion {
  user?: User;
}

export interface PackageVersionDocsContent {
  kind: "content";
  version: PackageVersionWithUser;
  comrakCss: string;
  script: string;
  breadcrumbs: BreadcrumbsCtx | null;
  toc: ToCCtx;
  main: DocsMainContent;
}

export type DocsMainContent =
  | { kind: "allSymbols"; value: AllSymbolsCtx }
  | { kind: "index"; value: ModuleDocCtx }
  | { kind: "file"; value: ModuleDocCtx }
  | { kind: "symbol"; value: SymbolGroupCtx };

export interface PackageVersionDocsRedirect {
  kind: "redirect";
  symbol: string;
}

export type PackageVersionDocs =
  | PackageVersionDocsContent
  | PackageVersionDocsRedirect;

export interface SourceDirEntry {
  name: string;
  size: number;
  kind: "dir" | "file";
}

export interface SourceDir {
  kind: "dir";
  entries: SourceDirEntry[];
}

export interface SourceFile {
  kind: "file";
  size: number;
  content: string | null;
  links: SourceLink[];
  rendered: string | null;
  truncated: boolean;
}

export interface SourceLink {
  start: number;
  end: number;
  href: string;
}

export interface PackageVersionSource {
  version: PackageVersionWithUser;
  comrakCss: string;
  script: string;
  source: SourceDir | SourceFile;
}

export interface StagedSource {
  comrakCss: string;
  script: string;
  source: SourceDir | SourceFile;
}

export interface Authorization {
  code: string;
  permissions: Permission[] | null;
  expiresAt: string;
}

export type PermissionPackagePublishScope = {
  permission: "package/publish";
  scope: string;
};

export type PermissionPackagePublishPackage = {
  permission: "package/publish";
  scope: string;
  package: string;
};

export type PermissionPackagePublishVersion = {
  permission: "package/publish";
  scope: string;
  package: string;
  version: string;
  tarballHash: string;
};

export type Permission =
  | PermissionPackagePublishScope
  | PermissionPackagePublishPackage
  | PermissionPackagePublishVersion;

export interface Dependency {
  kind: "jsr" | "npm";
  name: string;
  constraint: string;
  path: string;
  fallbackUrl: string | null;
}

export interface PackageVersionReference {
  scope: string;
  package: string;
  version: string;
}

export interface StatsPackage {
  scope: string;
  name: string;
  description: string;
}

export interface StatsPackageVersion {
  scope: string;
  package: string;
  version: string;
  description: string;
}

export interface Stats {
  newest: StatsPackage[];
  updated: StatsPackageVersion[];
  featured: StatsPackage[];
}

export interface List<T> {
  items: T[];
  total: number;
}

export interface Dependent {
  scope: string;
  package: string;
  versions: string[];
  totalVersions: number;
}

export interface Token {
  id: string;
  description: string | null;
  type: "web" | "device" | "personal";
  expiresAt: string | null;
  permissions: Permission[] | null;
  updatedAt: string;
  createdAt: string;
}

export interface CreatedToken {
  token: Token;
  secret: string;
}

export interface DependencyGraphJsrEntrypoint {
  type: "entrypoint" | "path";
  value: string;
}

export interface DependencyGraphKindJsr {
  type: "jsr";
  scope: string;
  package: string;
  version: string;
  entrypoint: DependencyGraphJsrEntrypoint;
  fallbackUrl: string | null;
}

export interface DependencyGraphKindNpm {
  type: "npm";
  package: string;
  version: string;
}
export interface DependencyGraphKindRoot {
  type: "root";
  path: string;
}

export interface DependencyGraphKindError {
  type: "error";
  error: string;
}

export type DependencyGraphKind =
  | DependencyGraphKindJsr
  | DependencyGraphKindNpm
  | DependencyGraphKindRoot
  | DependencyGraphKindError;

export interface DependencyGraphItem {
  id: number;
  dependency: DependencyGraphKind;
  children: number[];
  size: number | undefined;
  mediaType: string | undefined;
}

export type TicketKind =
  | "user_scope_quota_increase"
  | "scope_quota_increase"
  | "scope_claim"
  | "package_report"
  | "other"
  /// Opened by staff, addressed to the user who appears as its reporter.
  | "staff_outreach";

export interface NewTicket {
  kind: TicketKind;
  meta?: Record<string, string>;
  message: string;
}

export interface NewTicketMessage {
  message: string;
  /// Write this as a staff-only note rather than a reply.
  internal?: boolean;
}

/// Who wrote a message, or opened a ticket. A ticket that arrived by email has
/// only an address behind it until somebody claims it.
export type ApiTicketActor =
  | { kind: "user"; user: User }
  | {
    kind: "email";
    name: string | null;
    email: string;
    /// Whether the sending domain passed SPF and DKIM. When false the address is
    /// unproven and must be shown as such.
    emailVerified: boolean;
  }
  // JSR itself: the automatic acknowledgement sent when a ticket is opened by
  // email.
  | { kind: "system" };

export type TicketStatus =
  | "open"
  | "waiting_on_user"
  | "waiting_on_support"
  | "closed"
  | "spam";

/// Whether the message came from the person who opened the ticket (`inbound`)
/// or from JSR (`outbound`).
export type TicketMessageDirection = "inbound" | "outbound";

export interface ApiTicketAttachment {
  id: string;
  filename: string;
  contentType: string;
  sizeBytes: number;
}

export interface ApiTicketMessage {
  id: string;
  author: ApiTicketActor;
  direction: TicketMessageDirection;
  /// A note staff wrote to each other. Only ever present for a staff viewer —
  /// the API withholds these from everyone else.
  internal: boolean;
  message: string;
  attachments: ApiTicketAttachment[];
  updatedAt: string;
  createdAt: string;
}

export type TicketEventKind = "status_change" | "claimed";

export interface ApiTicketEvent {
  id: string;
  kind: TicketEventKind;
  /// The status moved to, for a status change.
  status: TicketStatus | null;
  actor: User;
  createdAt: string;
}

export type ApiTicketMessageOrEvent =
  | {
    kind: "message";
    message: ApiTicketMessage;
  }
  | {
    kind: "event";
    event: ApiTicketEvent;
  };

export interface ApiTicketOverview {
  id: string;
  ticketNumber: string;
  kind: TicketKind;
  reporter: ApiTicketActor;
  /// The email subject an email-opened ticket arrived with. Null for tickets
  /// opened through the web UI, whose title comes from `kind` and `meta`.
  subject: string | null;
  meta: Record<string, string>;
  status: TicketStatus;
  events: ApiTicketMessageOrEvent[];
  updatedAt: string;
  createdAt: string;
}

export interface AdminUpdateTicketRequest {
  status?: TicketStatus;
}

export interface ApiTicket {
  id: string;
  ticketNumber: string;
  kind: TicketKind;
  reporter: ApiTicketActor;
  subject: string | null;
  meta: Record<string, string>;
  status: TicketStatus;
  messages: ApiTicketMessage[];
  updatedAt: string;
  createdAt: string;
}

export interface AuditLog {
  actor: User;
  isSudo: boolean;
  action: string;
  meta: Record<string, unknown>;
  createdAt: string;
}

export interface PackageDownloads {
  total: DownloadDataPoint[];
  recentVersions: PackageDownloadsRecentVersion[];
}

export interface DownloadDataPoint {
  timeBucket: string;
  kind: "jsr_meta" | "npm_tarball";
  count: number;
}

export interface PackageDownloadsRecentVersion {
  version: string;
  downloads: DownloadDataPoint[];
}
