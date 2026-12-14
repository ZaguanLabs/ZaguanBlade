import React from 'react';
import { ChevronRight } from 'lucide-react';
import { getRelativePathSegments } from '../../utils/pathUtils';

interface BreadcrumbProps {
    filePath: string;
    workspaceRoot?: string;
}

export const Breadcrumb: React.FC<BreadcrumbProps> = ({ filePath, workspaceRoot }) => {
    const segments = getRelativePathSegments(filePath, workspaceRoot);

    if (segments.length === 0) return null;

    return (
        <div className="flex items-center gap-1.5 px-4 pt-2 pb-1 text-xs text-[var(--fg-tertiary)] font-mono overflow-x-auto whitespace-nowrap">
            {segments.map((segment, index) => (
                <React.Fragment key={index}>
                    {index > 0 && (
                        <ChevronRight className="w-3.5 h-3.5 shrink-0 opacity-50" aria-hidden="true" />
                    )}
                    <span
                        className={`${
                            index === segments.length - 1
                                ? 'text-[var(--fg-secondary)] font-medium'
                                : 'text-[var(--fg-tertiary)]'
                        }`}
                    >
                        {segment}
                    </span>
                </React.Fragment>
            ))}
        </div>
    );
};
