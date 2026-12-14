import React, { useEffect, useId, useRef, useState, useCallback } from 'react';
import { useTranslation } from 'react-i18next';
import { X, Check } from 'lucide-react';

interface RegionSelectorProps {
    isOpen: boolean;
    dataUrl: string;
    imageWidth: number;
    imageHeight: number;
    onCancel: () => void;
    onConfirm: (region: { x: number; y: number; width: number; height: number }) => void;
}

type Point = { x: number; y: number };

const clamp = (value: number, min: number, max: number) => Math.min(max, Math.max(min, value));

export const RegionSelector: React.FC<RegionSelectorProps> = ({
    isOpen,
    dataUrl,
    imageWidth,
    imageHeight,
    onCancel,
    onConfirm,
}) => {
    const { t } = useTranslation();
    const wrapperRef = useRef<HTMLDivElement>(null);
    const titleId = useId();
    const subtitleId = useId();
    const [dragStart, setDragStart] = useState<Point | null>(null);
    const [dragEnd, setDragEnd] = useState<Point | null>(null);
    const [isDragging, setIsDragging] = useState(false);
    const [imgSize, setImgSize] = useState<{ w: number; h: number } | null>(null);

    useEffect(() => {
        if (!isOpen) {
            setDragStart(null);
            setDragEnd(null);
            setIsDragging(false);
            setImgSize(null);
        }
    }, [isOpen]);

    const handleImageLoad = useCallback((e: React.SyntheticEvent<HTMLImageElement>) => {
        const img = e.currentTarget;
        setImgSize({ w: img.clientWidth, h: img.clientHeight });
    }, []);

    useEffect(() => {
        if (!isOpen || !wrapperRef.current) {
            return;
        }
        const updateSize = () => {
            const image = wrapperRef.current?.querySelector('img');
            if (image) {
                setImgSize({ w: image.clientWidth, h: image.clientHeight });
            }
        };
        updateSize();
        const observer = new ResizeObserver(updateSize);
        observer.observe(wrapperRef.current);
        return () => observer.disconnect();
    }, [isOpen, dataUrl]);

    const getRelativePoint = useCallback((clientX: number, clientY: number): Point | null => {
        const rect = wrapperRef.current?.getBoundingClientRect();
        if (!rect || rect.width <= 0 || rect.height <= 0) return null;
        return {
            x: clamp(clientX - rect.left, 0, rect.width),
            y: clamp(clientY - rect.top, 0, rect.height),
        };
    }, []);

    const handleMouseDown = (event: React.MouseEvent) => {
        event.preventDefault();
        const point = getRelativePoint(event.clientX, event.clientY);
        if (!point) return;
        setDragStart(point);
        setDragEnd(point);
        setIsDragging(true);
    };

    useEffect(() => {
        if (!isDragging) return;

        const handleGlobalMouseMove = (event: MouseEvent) => {
            const point = getRelativePoint(event.clientX, event.clientY);
            if (!point) return;
            setDragEnd(point);
        };

        const handleGlobalMouseUp = () => {
            setIsDragging(false);
        };

        window.addEventListener('mousemove', handleGlobalMouseMove);
        window.addEventListener('mouseup', handleGlobalMouseUp);

        return () => {
            window.removeEventListener('mousemove', handleGlobalMouseMove);
            window.removeEventListener('mouseup', handleGlobalMouseUp);
        };
    }, [getRelativePoint, isDragging]);

    if (!isOpen) return null;

    const selection = dragStart && dragEnd
        ? {
            left: Math.min(dragStart.x, dragEnd.x),
            top: Math.min(dragStart.y, dragEnd.y),
            width: Math.abs(dragEnd.x - dragStart.x),
            height: Math.abs(dragEnd.y - dragStart.y),
        }
        : null;

    const handleConfirm = () => {
        if (!selection || !imgSize || imgSize.w <= 0 || imgSize.h <= 0 || imageWidth <= 0 || imageHeight <= 0) {
            return;
        }
        const scaleX = imageWidth / imgSize.w;
        const scaleY = imageHeight / imgSize.h;
        const x = Math.round(selection.left * scaleX);
        const y = Math.round(selection.top * scaleY);
        const width = Math.round(selection.width * scaleX);
        const height = Math.round(selection.height * scaleY);
        if (!Number.isFinite(x) || !Number.isFinite(y) || width <= 0 || height <= 0) return;
        onConfirm({ x, y, width, height });
    };

    return (
        <div className="fixed inset-0 z-50 flex items-center justify-center bg-(--bg-app)/80">
            <div
                role="dialog"
                aria-modal="true"
                aria-labelledby={titleId}
                aria-describedby={subtitleId}
                className="relative w-full h-full max-w-6xl max-h-[90vh] mx-6 bg-(--bg-surface) border border-(--border-focus) rounded-(--panel-radius) shadow-(--shadow-xl) overflow-hidden flex flex-col"
            >
                <div className="flex items-center justify-between px-4 py-3 border-b border-(--border-subtle) shrink-0">
                    <div>
                        <div id={titleId} className="text-sm font-semibold text-(--fg-primary)">{t('screenshot.regionPickerTitle')}</div>
                        <div id={subtitleId} className="text-xs text-(--fg-tertiary)">{t('screenshot.dragToSelectArea')}</div>
                    </div>
                    <button
                        type="button"
                        aria-label={t('common.close')}
                        onClick={onCancel}
                        className="p-1 text-(--fg-tertiary) hover:text-(--fg-primary) hover:bg-(--bg-surface-hover) rounded-[calc(var(--panel-radius)*0.35)] transition"
                    >
                        <X aria-hidden="true" className="w-4 h-4" />
                    </button>
                </div>
                <div className="flex-1 flex items-center justify-center bg-(--bg-app) overflow-hidden min-h-0">
                    <div
                        ref={wrapperRef}
                        className="relative inline-block select-none"
                        style={{ cursor: isDragging ? 'crosshair' : 'crosshair' }}
                        onMouseDown={handleMouseDown}
                    >
                        <img
                            src={dataUrl}
                            alt={t('screenshot.screenshotAlt')}
                            onLoad={handleImageLoad}
                            className="block max-w-full max-h-[calc(90vh-120px)] select-none pointer-events-none"
                            draggable={false}
                        />
                        {selection && selection.width > 1 && selection.height > 1 && (
                            <div
                                className="absolute border-2 border-(--accent-ai) rounded-[calc(var(--panel-radius)*0.25)] pointer-events-none"
                                style={{
                                    left: `${selection.left}px`,
                                    top: `${selection.top}px`,
                                    width: `${selection.width}px`,
                                    height: `${selection.height}px`,
                                    backgroundColor: 'color-mix(in srgb, var(--accent-ai) 15%, transparent)',
                                }}
                            />
                        )}
                    </div>
                </div>
                <div className="flex items-center justify-end gap-2 px-4 py-3 border-t border-(--border-subtle) shrink-0">
                    <button
                        type="button"
                        onClick={onCancel}
                        className="px-3 py-1.5 text-xs font-medium text-(--fg-secondary) hover:text-(--fg-primary) hover:bg-(--bg-surface-hover) rounded-[calc(var(--panel-radius)*0.35)] transition"
                    >
                        {t('common.cancel')}
                    </button>
                    <button
                        type="button"
                        onClick={handleConfirm}
                        disabled={!selection || selection.width < 5 || selection.height < 5}
                        className="px-3 py-1.5 text-xs font-medium bg-(--accent-ai) text-(--fg-bright) rounded-[calc(var(--panel-radius)*0.35)] transition disabled:opacity-50 disabled:cursor-not-allowed inline-flex items-center gap-1.5"
                    >
                        <Check aria-hidden="true" className="w-3.5 h-3.5" />
                        {t('common.capture')}
                    </button>
                </div>
            </div>
        </div>
    );
};
