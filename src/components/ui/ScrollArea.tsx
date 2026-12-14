import React from 'react';
import { useSmoothWheelScroll } from '../../hooks/useSmoothWheelScroll';
import { cn } from '../../lib/utils';

type ScrollAreaProps = React.HTMLAttributes<HTMLDivElement>;

export const ScrollArea = React.forwardRef<HTMLDivElement, ScrollAreaProps>(({ className, ...props }, ref) => {
    const smoothScrollRef = useSmoothWheelScroll<HTMLDivElement>({ externalRef: ref });

    return (
        <div
            ref={smoothScrollRef}
            className={cn('overflow-y-auto', className)}
            {...props}
        />
    );
});

ScrollArea.displayName = 'ScrollArea';
