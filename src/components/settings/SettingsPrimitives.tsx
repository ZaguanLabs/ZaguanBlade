import React from 'react';
import { cn } from '../../lib/utils';

/**
 * Shared visual tokens & layout primitives for Settings tabs.
 * Keeps every tab in one cohesive, flat, hairline-structured visual vocabulary
 * instead of per-tab card soup and ad-hoc radii.
 */

export const settingsInputClass =
    'w-full rounded-(--radius-control) border border-(--border-default) bg-(--bg-surface) px-3 py-1.5 text-[13px] text-(--fg-primary) placeholder:text-(--fg-tertiary) transition-colors duration-150 focus:border-(--border-focus) focus:outline-none focus:ring-1 focus:ring-(--border-focus)/40 disabled:cursor-not-allowed disabled:opacity-55';

export const settingsSelectClass =
    'appearance-none rounded-(--radius-control) border border-(--border-default) bg-(--bg-surface) px-3 py-1.5 pr-8 text-[13px] text-(--fg-primary) transition-colors duration-150 hover:border-(--fg-tertiary) focus:border-(--border-focus) focus:outline-none focus:ring-1 focus:ring-(--border-focus)/40 disabled:cursor-not-allowed disabled:opacity-55 cursor-pointer';

export const settingsPrimaryButtonClass =
    'inline-flex items-center justify-center gap-1.5 rounded-(--radius-control) bg-(--accent-ai) px-3.5 py-1.5 text-[13px] font-medium text-(--fg-on-accent) transition-[filter,opacity] duration-150 hover:brightness-110 focus:outline-none focus-visible:ring-2 focus-visible:ring-(--border-focus) focus-visible:ring-offset-1 focus-visible:ring-offset-(--bg-editor) disabled:cursor-not-allowed disabled:opacity-45 cursor-pointer';

export const settingsSecondaryButtonClass =
    'inline-flex items-center justify-center gap-1.5 rounded-(--radius-control) border border-(--border-default) bg-(--bg-surface) px-3 py-1.5 text-[13px] font-medium text-(--fg-primary) transition-colors duration-150 hover:bg-(--bg-surface-hover) hover:border-(--fg-tertiary)/60 focus:outline-none focus-visible:ring-2 focus-visible:ring-(--border-focus) disabled:cursor-not-allowed disabled:opacity-45 cursor-pointer';

export const settingsSubtleButtonClass =
    'inline-flex items-center justify-center gap-1.5 rounded-(--radius-control) border border-(--border-default) bg-transparent px-2.5 py-1 text-xs font-medium text-(--fg-secondary) transition-colors duration-150 hover:bg-(--bg-surface-hover) hover:text-(--fg-primary) focus:outline-none focus-visible:ring-2 focus-visible:ring-(--border-focus) disabled:cursor-not-allowed disabled:opacity-45 cursor-pointer';

export const settingsDangerButtonClass =
    'inline-flex items-center justify-center gap-1.5 rounded-(--radius-control) border border-[color-mix(in_srgb,var(--state-danger)_35%,transparent)] bg-[color-mix(in_srgb,var(--state-danger)_10%,transparent)] px-3 py-1.5 text-xs font-medium text-(--state-danger) transition-colors duration-150 hover:bg-[color-mix(in_srgb,var(--state-danger)_18%,transparent)] focus:outline-none focus-visible:ring-2 focus-visible:ring-(--state-danger) disabled:cursor-not-allowed disabled:opacity-45 cursor-pointer';

export const SettingsSectionHeader: React.FC<{
    title: string;
    description?: string;
    action?: React.ReactNode;
}> = ({ title, description, action }) => (
    <div className="flex items-start justify-between gap-4 pb-4 border-b border-(--border-subtle)">
        <div className="min-w-0">
            <h3 className="text-[15px] font-semibold tracking-[-0.01em] text-(--fg-primary)">
                {title}
            </h3>
            {description && (
                <p className="mt-1 text-[13px] leading-relaxed text-(--fg-secondary) max-w-[68ch]">
                    {description}
                </p>
            )}
        </div>
        {action ? <div className="shrink-0">{action}</div> : null}
    </div>
);

export const SettingsGroup: React.FC<{
    title?: string;
    action?: React.ReactNode;
    children: React.ReactNode;
    className?: string;
    bodyClassName?: string;
}> = ({ title, action, children, className, bodyClassName }) => (
    <section className={cn('space-y-2', className)}>
        {(title || action) && (
            <div className="flex items-center justify-between gap-3 px-0.5">
                {title ? (
                    <h4 className="text-[11px] font-semibold uppercase tracking-[0.08em] text-(--fg-tertiary)">
                        {title}
                    </h4>
                ) : <span />}
                {action}
            </div>
        )}
        <div
            className={cn(
                'rounded-(--radius-dialog) border border-(--border-default) bg-[color-mix(in_srgb,var(--bg-panel)_68%,var(--bg-editor))] divide-y divide-(--border-subtle)',
                bodyClassName,
            )}
        >
            {children}
        </div>
    </section>
);

export const SettingsRow: React.FC<{
    label: React.ReactNode;
    labelId?: string;
    description?: React.ReactNode;
    badge?: React.ReactNode;
    control: React.ReactNode;
    className?: string;
    align?: 'center' | 'start';
}> = ({ label, labelId, description, badge, control, className, align = 'center' }) => (
    <div
        className={cn(
            'flex justify-between gap-4 px-4 py-3',
            align === 'start' ? 'items-start' : 'items-center',
            className,
        )}
    >
        <div className="min-w-0 flex-1">
            <div className="flex flex-wrap items-center gap-2">
                <div id={labelId} className="text-[13px] font-medium text-(--fg-primary)">
                    {label}
                </div>
                {badge}
            </div>
            {description ? (
                <p className="mt-0.5 text-xs leading-relaxed text-(--fg-tertiary) max-w-[62ch]">
                    {description}
                </p>
            ) : null}
        </div>
        <div className="shrink-0">{control}</div>
    </div>
);

export const SettingsBadge: React.FC<{
    tone?: 'neutral' | 'accent' | 'success' | 'warning' | 'danger';
    children: React.ReactNode;
    className?: string;
}> = ({ tone = 'neutral', children, className }) => {
    const toneClass = {
        neutral: 'border-(--border-default) bg-(--bg-surface) text-(--fg-secondary)',
        accent: 'border-[color-mix(in_srgb,var(--accent-ai)_35%,transparent)] bg-[color-mix(in_srgb,var(--accent-ai)_12%,transparent)] text-(--accent-ai)',
        success: 'border-[color-mix(in_srgb,var(--accent-green)_35%,transparent)] bg-[color-mix(in_srgb,var(--accent-green)_12%,transparent)] text-(--accent-green)',
        warning: 'border-[color-mix(in_srgb,var(--accent-warning)_38%,transparent)] bg-[color-mix(in_srgb,var(--accent-warning)_12%,transparent)] text-(--accent-warning)',
        danger: 'border-[color-mix(in_srgb,var(--state-danger)_35%,transparent)] bg-[color-mix(in_srgb,var(--state-danger)_12%,transparent)] text-(--state-danger)',
    }[tone];

    return (
        <span
            className={cn(
                'inline-flex items-center gap-1 rounded-full border px-2 py-0.5 text-[11px] font-medium leading-4',
                toneClass,
                className,
            )}
        >
            {children}
        </span>
    );
};

export const SettingsAlert: React.FC<{
    tone?: 'danger' | 'warning' | 'info' | 'success';
    children: React.ReactNode;
    className?: string;
}> = ({ tone = 'info', children, className }) => {
    const toneClass = {
        danger: 'border-[color-mix(in_srgb,var(--state-danger)_32%,transparent)] bg-[color-mix(in_srgb,var(--state-danger)_10%,transparent)] text-(--state-danger)',
        warning: 'border-[color-mix(in_srgb,var(--accent-warning)_34%,transparent)] bg-[color-mix(in_srgb,var(--accent-warning)_10%,transparent)] text-(--accent-warning)',
        success: 'border-[color-mix(in_srgb,var(--accent-green)_32%,transparent)] bg-[color-mix(in_srgb,var(--accent-green)_10%,transparent)] text-(--accent-green)',
        info: 'border-(--border-default) bg-(--bg-surface)/60 text-(--fg-secondary)',
    }[tone];

    return (
        <div
            role={tone === 'danger' ? 'alert' : 'status'}
            className={cn('rounded-(--radius-control) border px-3 py-2 text-xs leading-relaxed', toneClass, className)}
        >
            {children}
        </div>
    );
};
