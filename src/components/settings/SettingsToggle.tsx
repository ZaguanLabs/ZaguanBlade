import React from 'react';

interface ToggleProps {
    id?: string;
    checked: boolean;
    onChange: (checked: boolean) => void;
    disabled?: boolean;
    ariaLabel?: string;
    ariaLabelledBy?: string;
}

export const SettingsToggle: React.FC<ToggleProps> = ({
    id,
    checked,
    onChange,
    disabled = false,
    ariaLabel,
    ariaLabelledBy,
}) => {
    return (
        <button
            id={id}
            type="button"
            role="switch"
            aria-checked={checked}
            aria-label={ariaLabel}
            aria-labelledby={ariaLabelledBy}
            disabled={disabled}
            onClick={() => onChange(!checked)}
            className={`relative inline-flex h-[22px] w-[38px] shrink-0 items-center rounded-full border p-[2px] transition-colors duration-150 focus:outline-none focus-visible:ring-2 focus-visible:ring-(--border-focus) focus-visible:ring-offset-2 focus-visible:ring-offset-(--bg-editor) disabled:cursor-not-allowed disabled:opacity-45 ${
                checked
                    ? 'border-transparent bg-(--accent-ai)'
                    : 'border-(--border-default) bg-[color-mix(in_srgb,var(--fg-tertiary)_24%,var(--bg-app))] hover:border-(--fg-tertiary)'
            } ${disabled ? '' : 'cursor-pointer'}`}
        >
            <span
                aria-hidden="true"
                className={`pointer-events-none block h-4 w-4 rounded-full shadow-sm transition-transform duration-150 ${
                    checked
                        ? 'translate-x-4 bg-(--fg-on-accent)'
                        : 'translate-x-0 bg-(--fg-primary)'
                }`}
            />
        </button>
    );
};
