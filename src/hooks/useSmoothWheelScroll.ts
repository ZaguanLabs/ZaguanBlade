import { useCallback, useEffect, useRef, useState, type ForwardedRef, type MutableRefObject } from 'react';

const LINE_HEIGHT_PX = 16;
const SETTLE_THRESHOLD_PX = 0.5;
const WHEEL_EASING = 0.24;
const EXTERNAL_SCROLL_DIVERGENCE_PX = 2;

type NativeWheelHandler = (event: WheelEvent) => void;
export type SmoothWheelOptions<T extends HTMLElement> = {
    disabled?: boolean;
    resetKey?: unknown;
    onWheel?: NativeWheelHandler;
    externalRef?: ForwardedRef<T> | MutableRefObject<T | null>;
};
type LegacyMediaQueryList = MediaQueryList & {
    addListener?: (listener: (event: MediaQueryListEvent) => void) => void;
    removeListener?: (listener: (event: MediaQueryListEvent) => void) => void;
};

function clamp(value: number, min: number, max: number) {
    return Math.min(max, Math.max(min, value));
}

function normalizeWheelDelta(event: WheelEvent, element: HTMLElement) {
    if (event.deltaMode === window.WheelEvent.DOM_DELTA_LINE) {
        return event.deltaY * LINE_HEIGHT_PX;
    }

    if (event.deltaMode === window.WheelEvent.DOM_DELTA_PAGE) {
        return event.deltaY * element.clientHeight * 0.9;
    }

    return event.deltaY;
}

function canScrollVertically(element: HTMLElement, deltaY: number) {
    const maxScrollTop = Math.max(0, element.scrollHeight - element.clientHeight);
    if (maxScrollTop <= 0) {
        return false;
    }

    if (deltaY < 0 && element.scrollTop <= 0) {
        return false;
    }

    if (deltaY > 0 && element.scrollTop >= maxScrollTop) {
        return false;
    }

    return true;
}

function hasNestedScrollable(target: EventTarget | null, root: HTMLElement, deltaY: number) {
    let element = target instanceof HTMLElement ? target : null;

    while (element && element !== root) {
        const style = window.getComputedStyle(element);
        const canOverflow = style.overflowY === 'auto' || style.overflowY === 'scroll';

        if (canOverflow && canScrollVertically(element, deltaY)) {
            return true;
        }

        element = element.parentElement;
    }

    return false;
}

function assignRef<T>(ref: ForwardedRef<T> | MutableRefObject<T | null> | undefined, node: T | null) {
    if (!ref) return;
    if (typeof ref === 'function') {
        ref(node);
    } else {
        (ref as MutableRefObject<T | null>).current = node;
    }
}

export function useSmoothWheelScroll<T extends HTMLElement>(
    options: SmoothWheelOptions<T> = {},
): (node: T | null) => void {
    const [element, setElement] = useState<T | null>(null);
    const currentNodeRef = useRef<T | null>(null);
    const frameRef = useRef<number | null>(null);
    const targetScrollTopRef = useRef(0);
    const lastAnimatedScrollTopRef = useRef<number | null>(null);
    const reduceMotionRef = useRef(false);
    const onWheelRef = useRef(options.onWheel);
    const disabledRef = useRef(Boolean(options.disabled));
    const externalRefRef = useRef(options.externalRef);

    onWheelRef.current = options.onWheel;
    disabledRef.current = Boolean(options.disabled);
    externalRefRef.current = options.externalRef;

    const stopAnimation = useCallback(() => {
        if (frameRef.current !== null) {
            cancelAnimationFrame(frameRef.current);
            frameRef.current = null;
        }
        lastAnimatedScrollTopRef.current = null;
    }, []);

    useEffect(() => {
        const mediaQuery = window.matchMedia('(prefers-reduced-motion: reduce)');
        const updatePreference = () => {
            reduceMotionRef.current = mediaQuery.matches;
        };

        updatePreference();
        const legacyMediaQuery = mediaQuery as LegacyMediaQueryList;

        if (typeof mediaQuery.addEventListener === 'function') {
            mediaQuery.addEventListener('change', updatePreference);
        } else {
            legacyMediaQuery.addListener?.(updatePreference);
        }

        return () => {
            if (typeof mediaQuery.removeEventListener === 'function') {
                mediaQuery.removeEventListener('change', updatePreference);
            } else {
                legacyMediaQuery.removeListener?.(updatePreference);
            }
            stopAnimation();
        };
    }, [stopAnimation]);

    useEffect(() => {
        stopAnimation();
    }, [options.resetKey, stopAnimation]);

    const animate = useCallback((scrollElement: T) => {
        const step = () => {
            const current = scrollElement.scrollTop;
            const target = targetScrollTopRef.current;
            const distance = target - current;

            if (Math.abs(distance) <= SETTLE_THRESHOLD_PX) {
                scrollElement.scrollTop = target;
                lastAnimatedScrollTopRef.current = scrollElement.scrollTop;
                frameRef.current = null;
                return;
            }

            scrollElement.scrollTop = current + distance * WHEEL_EASING;
            lastAnimatedScrollTopRef.current = scrollElement.scrollTop;
            frameRef.current = requestAnimationFrame(step);
        };

        lastAnimatedScrollTopRef.current = scrollElement.scrollTop;
        frameRef.current = requestAnimationFrame(step);
    }, []);

    useEffect(() => {
        if (!element) {
            return;
        }

        const handleWheel = (event: WheelEvent) => {
            onWheelRef.current?.(event);

            if (event.defaultPrevented || disabledRef.current || reduceMotionRef.current || event.ctrlKey || event.metaKey) {
                return;
            }

            if (Math.abs(event.deltaY) <= Math.abs(event.deltaX)) {
                return;
            }

            const deltaY = normalizeWheelDelta(event, element);

            if (!canScrollVertically(element, deltaY) || hasNestedScrollable(event.target, element, deltaY)) {
                return;
            }

            event.preventDefault();

            const maxScrollTop = Math.max(0, element.scrollHeight - element.clientHeight);
            const baseScrollTop = frameRef.current === null ? element.scrollTop : targetScrollTopRef.current;
            targetScrollTopRef.current = clamp(baseScrollTop + deltaY, 0, maxScrollTop);

            if (frameRef.current === null) {
                animate(element);
            }
        };

        const handleNativeScroll = () => {
            if (frameRef.current === null || lastAnimatedScrollTopRef.current === null) {
                return;
            }
            if (Math.abs(element.scrollTop - lastAnimatedScrollTopRef.current) > EXTERNAL_SCROLL_DIVERGENCE_PX) {
                stopAnimation();
            }
        };

        element.addEventListener('wheel', handleWheel, { passive: false });
        element.addEventListener('pointerdown', stopAnimation, { passive: true });
        element.addEventListener('touchstart', stopAnimation, { passive: true });
        element.addEventListener('scroll', handleNativeScroll, { passive: true });

        return () => {
            element.removeEventListener('wheel', handleWheel);
            element.removeEventListener('pointerdown', stopAnimation);
            element.removeEventListener('touchstart', stopAnimation);
            element.removeEventListener('scroll', handleNativeScroll);
            stopAnimation();
        };
    }, [animate, element, stopAnimation]);

    return useCallback((node: T | null) => {
        assignRef(externalRefRef.current, node);
        if (currentNodeRef.current !== node) {
            currentNodeRef.current = node;
            setElement(node);
        }
    }, []);
}
