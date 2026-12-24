import type * as React from 'react';

export type Tone = 'good' | 'warning' | 'danger' | 'info' | 'verified' | 'neutral' | 'offline';
export type DiskState = 'connected' | 'offline' | 'scheduled' | 'writing' | 'attention' | 'failed' | 'quarantined' | 'new' | 'retired';
export type JobState = 'running' | 'queued' | 'waiting' | 'succeeded' | 'partial' | 'failed' | 'missed' | 'cancelled';
export type VerifyState = 'verified' | 'unverified' | 'overdue' | 'failed' | 'running';
export type SiteState = 'local' | 'connected' | 'stale' | 'lost';
export type HealthState = 'healthy' | 'degraded' | 'down' | 'unknown';
export type Severity = 'info' | 'ok' | 'verified' | 'warning' | 'error' | 'audit';

export interface IconProps { name: string; size?: number; spin?: boolean; title?: string; strokeWidth?: number; className?: string }
export declare function Icon(p: IconProps): React.ReactElement;
export interface LogoProps { size?: number; wordmark?: boolean; href?: string }
export declare function Logo(p: LogoProps): React.ReactElement;
export declare function Mark(p: { size?: number; label?: string }): React.ReactElement;
export interface ButtonProps { variant?: 'primary' | 'secondary' | 'ghost' | 'danger'; size?: 'sm'; icon?: string; iconAfter?: string; href?: string; type?: 'button' | 'submit'; disabled?: boolean; title?: string; 'aria-label'?: string; onClick?: (e: React.MouseEvent) => void; children?: React.ReactNode }
export declare function Button(p: ButtonProps): React.ReactElement;
export interface BadgeProps { kind: 'disk' | 'job' | 'verify' | 'site' | 'severity' | 'health'; state: string; label?: string; detail?: string; variant?: 'pill' | 'dot'; title?: string }
export declare function Badge(p: BadgeProps): React.ReactElement;
export interface BentoGridProps { layout?: 'overview'; children?: React.ReactNode }
export declare function BentoGrid(p: BentoGridProps): React.ReactElement;
export interface BentoCardProps { title?: React.ReactNode; icon?: string; meta?: React.ReactNode; actions?: React.ReactNode; area?: 'health' | 'storage' | 'sched' | 'jobs' | 'disks' | 'verify' | 'cat' | 'sites' | 'events'; span?: 3 | 4 | 5 | 6 | 7 | 8 | 12; rows?: 2; flush?: boolean; hero?: boolean; tone?: Tone; id?: string; footer?: React.ReactNode; footerLink?: { label: string; href?: string }; state?: 'ready' | 'loading' | 'empty' | 'error' | 'disconnected' | 'stale'; stateTitle?: string; stateText?: string; stateAction?: React.ReactNode; staleText?: string; children?: React.ReactNode }
export declare function BentoCard(p: BentoCardProps): React.ReactElement;
export interface MetricProps { label: string; value: React.ReactNode; unit?: string; sub?: React.ReactNode; size?: 'sm' }
export declare function Metric(p: MetricProps): React.ReactElement;
export interface OutcomeStripProps { days: { date?: string; ok: number; partial: number; fail: number }[]; from?: string; to?: string; label?: string }
export declare function OutcomeStrip(p: OutcomeStripProps): React.ReactElement;
export interface HealthPanelProps { status: HealthState; verdict?: string; summary?: React.ReactNode; issues?: { severity: Severity; title: string; detail: React.ReactNode; action?: { label: string; href?: string } }[]; subsystems?: { name: string; state: HealthState; label?: string; detail?: string }[]; figures?: { label: string; value: string; unit?: string; sub?: string; tone?: Tone }[]; outcomes?: OutcomeStripProps }
export declare function HealthPanel(p: HealthPanelProps): React.ReactElement;
export interface StorageOverviewProps { total: number; totalLabel: string; freeLabel?: string; segments: { label: string; value: number; color: string }[]; disks: { id: string; usedPct: number; used: string; size: string; stale?: boolean; asOf?: string }[]; diskCount?: number; disksSub?: string; lastBackup: string; lastBackupUnit?: string; lastBackupSub?: string; labels?: [string, string, string]; note?: string }
export declare function StorageOverview(p: StorageOverviewProps): React.ReactElement;
export interface ProgressProps { value: number; tone?: Tone; live?: boolean; label?: string; hidePct?: boolean }
export declare function Progress(p: ProgressProps): React.ReactElement;
export interface Job { id: string; source: string; sourcePath: string; dest: string; destKind?: 'disk' | 'cloud' | 'landing'; state: JobState; progress: number | null; progressNote?: string; start: string; duration: string; last?: JobState }
export declare function JobTable(p: { jobs: Job[] }): React.ReactElement;
export interface ExecutionTimelineProps { lanes: { name: string; runs: { start: number; end: number; state: JobState | 'planned'; label: string }[] }[]; now?: number; ticks?: string[]; hours?: number; title?: string; label?: string }
export declare function ExecutionTimeline(p: ExecutionTimelineProps): React.ReactElement;
export interface Disk { id: string; serial: string; size: string; state: DiskState; note: string; seen: string; href?: string }
export declare function DiskList(p: { disks: Disk[]; summary?: { connected: number; offline: number; scheduled: number; attention: number } }): React.ReactElement;
export interface VerificationSummaryProps { coverage: number; summary: string; window?: string; outstanding?: string; repos: { name: string; state: VerifyState; last: string; history: ('v' | 'f' | 'o' | '')[] }[] }
export declare function VerificationSummary(p: VerificationSummaryProps): React.ReactElement;
export interface ScheduleItem { time: string; day: string; title: string; detail: string; requires?: { disk: string; state?: DiskState; ok: boolean }; countdown?: string; next?: boolean }
export declare function ScheduleList(p: { items: ScheduleItem[] }): React.ReactElement;
export declare function CatalogueSummary(p: { stats: { label: string; value: string; unit?: string }[]; datasets: { name: string; snapshots: number; size: string; color: string; path?: string }[] }): React.ReactElement;
export interface Site { name: string; state: SiteState; short: string; detail: string; latency?: string }
export declare function SiteTopology(p: { sites: Site[] }): React.ReactElement;
export interface EventItem { id: string; t: string; iso: string; severity: Severity; msg: React.ReactNode; meta?: string; isNew?: boolean }
export declare function EventStream(p: { events: EventItem[]; filters?: boolean }): React.ReactElement;
export interface AlertProps { tone?: Tone; title: React.ReactNode; icon?: string; log?: string; actions?: React.ReactNode; onClose?: () => void; children?: React.ReactNode }
export declare function Alert(p: AlertProps): React.ReactElement;
export interface ConfirmDialogProps { title: string; description: React.ReactNode; details?: Record<string, string>; impact?: React.ReactNode; confirmText: string; actionLabel?: string; icon?: string; inline?: boolean; onConfirm?: () => void; onCancel?: () => void }
export declare function ConfirmDialog(p: ConfirmDialogProps): React.ReactElement;
export interface MenuItem { label?: string; icon?: string; meta?: string; checked?: boolean; onSelect?: () => void; heading?: string; sep?: boolean; render?: () => React.ReactNode }
export declare function Menu(p: { renderTrigger: (props: { onClick: () => void; 'aria-expanded': boolean; 'aria-haspopup': 'menu' }) => React.ReactNode; items: MenuItem[]; align?: 'left' | 'right'; width?: number }): React.ReactElement;
export interface AppShellProps { title?: string; active?: 'overview' | 'disks' | 'sources' | 'jobs' | 'schedules' | 'verification' | 'catalogue' | 'sites' | 'logs' | 'notifications' | 'settings'; crumbs?: string[]; sites?: Site[]; site?: string; onSiteChange?: (name: string) => void; health?: { state: HealthState; detail?: string }; notifications?: { severity: Severity; title: string; time: string; href?: string }[]; user?: { name: string; initials: string; role: string }; counts?: Record<string, { n: number; tone?: Tone; label?: string }>; sample?: boolean; theme?: 'dark' | 'light'; onToggleTheme?: () => void; collapsed?: boolean; version?: string; children?: React.ReactNode }
export declare function AppShell(p: AppShellProps): React.ReactElement;

declare global { interface Window { MB: { Icon: typeof Icon; Mark: typeof Mark; Logo: typeof Logo; Button: typeof Button; Badge: typeof Badge; BentoGrid: typeof BentoGrid; BentoCard: typeof BentoCard; Metric: typeof Metric; HealthPanel: typeof HealthPanel; OutcomeStrip: typeof OutcomeStrip; StorageOverview: typeof StorageOverview; Progress: typeof Progress; JobTable: typeof JobTable; ExecutionTimeline: typeof ExecutionTimeline; DiskList: typeof DiskList; VerificationSummary: typeof VerificationSummary; ScheduleList: typeof ScheduleList; CatalogueSummary: typeof CatalogueSummary; SiteTopology: typeof SiteTopology; EventStream: typeof EventStream; Alert: typeof Alert; ConfirmDialog: typeof ConfirmDialog; Menu: typeof Menu; AppShell: typeof AppShell; stateOf(kind: string, state: string): { tone: Tone; icon: string; label: string }; icons: string[] } } }
