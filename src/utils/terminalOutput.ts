function stripAnsiEscapes(data: string): string {
    return data
        .replace(/\u001b\[[0-?]*[ -\/]*[@-~]/g, '')
        .replace(/\u001b\][^\u0007]*(?:\u0007|\u001b\\)/g, '');
}

/**
 * Strip any remaining BLADE sentinel artifacts from terminal output while
 * preserving intentional blank lines and chunk-leading newlines.
 */
export function sanitizeTerminalOutput(data: string): string {
    const segments = data.split(/(\r?\n)/);
    const parts: string[] = [];
    let skipNextNewline = false;

    for (const segment of segments) {
        if (segment === '\n' || segment === '\r\n') {
            if (skipNextNewline) {
                skipNextNewline = false;
                continue;
            }
            parts.push(segment);
            continue;
        }

        const plainLine = stripAnsiEscapes(segment);
        const trimmed = plainLine.trim();
        const isBladeWrapperLine = trimmed.includes('##BLADE_CMD_')
            || trimmed.includes('__blade_ec')
            || trimmed.includes('__blade_pid')
            || trimmed.includes('unset __blade_ec __blade_pid')
            || trimmed.includes('[run_command] detached pid=');

        if (isBladeWrapperLine) {
            skipNextNewline = true;
            continue;
        }

        skipNextNewline = false;
        if (segment.length > 0) {
            parts.push(segment);
        }
    }

    return parts.join('');
}
