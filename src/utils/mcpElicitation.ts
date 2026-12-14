export interface McpElicitationChoice { value: string; label: string }

export type McpElicitationField = { name: string; title: string | null; description: string | null; required: boolean } & (
    | { kind: 'text'; min_length: number | null; max_length: number; format: 'email' | 'uri' | 'date' | 'date-time' | null; default: string | null }
    | { kind: 'number'; integer: boolean; minimum: number | null; maximum: number | null; default: number | null }
    | { kind: 'boolean'; default: boolean | null }
    | { kind: 'choice'; options: McpElicitationChoice[]; multiple: boolean; min_items: number | null; max_items: number | null; default: string[] }
);

/** A request for input as Blade shows it, from an MCP server or an ACP agent. */
export type ElicitationRequest = { request_id: string; message: string } & (
    | { mode: 'form'; fields: McpElicitationField[] }
    | { mode: 'url'; url: string; host: string }
);

export type McpElicitation = ElicitationRequest & { server_name: string; tool_name: string };

/** What each input holds while the user edits it. */
export type FieldValue = string | boolean | string[];

export function initialValues(fields: McpElicitationField[]): Record<string, FieldValue> {
    return Object.fromEntries(fields.map(field => {
        switch (field.kind) {
            case 'text': return [field.name, field.default ?? ''];
            case 'number': return [field.name, field.default === null ? '' : String(field.default)];
            case 'boolean': return [field.name, field.default ?? false];
            case 'choice': return [field.name, field.multiple ? field.default : field.default[0] ?? ''];
        }
    }));
}

function isValidCalendarDate(year: number, month: number, day: number): boolean {
    if (month < 1 || month > 12 || day < 1 || day > 31) return false;
    const date = new Date(Date.UTC(year, month - 1, day));
    return date.getUTCFullYear() === year
        && date.getUTCMonth() === month - 1
        && date.getUTCDate() === day;
}

function isValidTextFormat(format: 'email' | 'uri' | 'date' | 'date-time', value: string): boolean {
    switch (format) {
        case 'email': {
            if (/\s/.test(value)) return false;
            const parts = value.split('@');
            if (parts.length !== 2) return false;
            const [user, domain] = parts;
            return user.length > 0 && domain.includes('.') && !domain.startsWith('.') && !domain.endsWith('.');
        }
        case 'uri': {
            try {
                new URL(value);
                return true;
            } catch {
                return false;
            }
        }
        case 'date': {
            const match = /^(\d{4})-(\d{2})-(\d{2})$/.exec(value);
            if (!match) return false;
            return isValidCalendarDate(Number(match[1]), Number(match[2]), Number(match[3]));
        }
        case 'date-time': {
            const match = /^(\d{4})-(\d{2})-(\d{2})[T ](\d{2}):(\d{2}):(\d{2})(?:\.\d+)?(?:Z|[+-]\d{2}:\d{2})$/i.exec(value);
            if (!match) return false;
            const hour = Number(match[4]);
            const minute = Number(match[5]);
            const second = Number(match[6]);
            if (hour > 23 || minute > 59 || second > 60) return false;
            if (!isValidCalendarDate(Number(match[1]), Number(match[2]), Number(match[3]))) return false;
            return Number.isFinite(Date.parse(value));
        }
    }
}

/** Content for an accept, or the names of fields that are missing or invalid.
 * Empty optional fields are omitted. The backend validates again. */
export function elicitationContent(fields: McpElicitationField[], values: Record<string, FieldValue>):
    { content: Record<string, unknown>; invalid: string[] } {
    const content: Record<string, unknown> = {};
    const invalid: string[] = [];
    for (const field of fields) {
        const value = values[field.name];
        const isEmptyArray = Array.isArray(value) && value.length === 0;
        const empty = value === ''
            || value === undefined
            || (isEmptyArray && (!field.required || field.kind !== 'choice' || field.min_items !== 0));
        if (field.kind !== 'boolean' && empty) {
            if (field.required) invalid.push(field.name);
            continue;
        }
        switch (field.kind) {
            case 'text': {
                const text = String(value);
                const length = [...text].length;
                if (
                    length > field.max_length
                    || (field.min_length !== null && length < field.min_length)
                    || (field.format !== null && !isValidTextFormat(field.format, text))
                ) invalid.push(field.name);
                else content[field.name] = text;
                break;
            }
            case 'number': {
                const number = Number(String(value).trim());
                if (!Number.isFinite(number) || (field.integer && !Number.isInteger(number))
                    || (field.minimum !== null && number < field.minimum) || (field.maximum !== null && number > field.maximum)) invalid.push(field.name);
                else content[field.name] = number;
                break;
            }
            case 'boolean':
                content[field.name] = value === true;
                break;
            case 'choice': {
                const items = Array.isArray(value) ? value : [String(value)];
                const allowed = new Set(field.options.map(option => option.value));
                if (field.multiple) {
                    const unique = new Set(items);
                    if (
                        unique.size !== items.length
                        || items.some(item => !allowed.has(item))
                        || (field.min_items !== null && items.length < field.min_items)
                        || (field.max_items !== null && items.length > field.max_items)
                    ) invalid.push(field.name);
                    else content[field.name] = items;
                } else if (!allowed.has(items[0])) {
                    invalid.push(field.name);
                } else {
                    content[field.name] = items[0];
                }
                break;
            }
        }
    }
    return { content, invalid };
}
