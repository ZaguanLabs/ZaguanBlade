#!/usr/bin/env bun
/**
 * Performance manifest generator for Zaguán Blade.
 *
 * Emits a JSON file containing the reproducible context for a benchmark run:
 * commit, toolchain versions, OS, CPU, build profile, corpus hashes, and an
 * empty results array ready to be filled by measurement scripts.
 *
 * Usage:
 *   bun scripts/benchmark/perf-manifest.ts --out=benchmark-results/manifest.json
 */

import { execSync } from "node:child_process";
import { readFileSync, writeFileSync, mkdirSync } from "node:fs";
import { dirname, join } from "node:path";

function run(command: string): string {
    try {
        return execSync(command, { encoding: "utf8", stdio: "pipe" }).trim();
    } catch (_error) {
        return "";
    }
}

function parseArgs(): { out: string; tag?: string } {
    const out = process.argv
        .find((a) => a.startsWith("--out="))
        ?.slice("--out=".length);
    const tag = process.argv
        .find((a) => a.startsWith("--tag="))
        ?.slice("--tag=".length);
    if (!out) {
        console.error("Usage: bun scripts/benchmark/perf-manifest.ts --out=PATH [--tag=LABEL]");
        process.exit(1);
    }
    return { out, tag };
}

function cpuInfo(): { model: string; cores: number } {
    let model = "";
    let cores = 0;
    try {
        const info = execSync("cat /proc/cpuinfo", { encoding: "utf8" });
        const modelMatch = info.match(/model name\s*:\s*(.+)/);
        if (modelMatch) model = modelMatch[1].trim();
        const physicalMatches = info.match(/^physical id\s*:/gm);
        if (physicalMatches) {
            cores = new Set(physicalMatches).size;
        }
    } catch (_error) {
        // Non-Linux hosts may not expose /proc/cpuinfo.
    }
    return { model, cores };
}

function readCargoReleaseProfile(): Record<string, string | number | boolean | null> {
    const profile: Record<string, string | number | boolean | null> = {
        cargo_profile: "release",
        lto: null,
        codegen_units: null,
        panic: null,
        opt_level: null,
        strip: null,
    };

    try {
        const cargoToml = readFileSync(join(process.cwd(), "src-tauri", "Cargo.toml"), "utf8");
        const sectionMatch = cargoToml.match(/\[profile\.release\]([\s\S]*?)(?:\n\[|$)/);
        if (!sectionMatch) return profile;

        for (const rawLine of sectionMatch[1].split(/\r?\n/)) {
            const line = rawLine.replace(/#.*$/, "").trim();
            if (!line) continue;
            const eq = line.indexOf("=");
            if (eq === -1) continue;
            const key = line.slice(0, eq).trim().replace(/-/g, "_");
            const rawValue = line.slice(eq + 1).trim();
            if (!(key in profile)) continue;

            if (rawValue === "true") {
                profile[key] = true;
            } else if (rawValue === "false") {
                profile[key] = false;
            } else if (/^\d+$/.test(rawValue)) {
                profile[key] = Number.parseInt(rawValue, 10);
            } else {
                profile[key] = rawValue.replace(/^["']|["']$/g, "");
            }
        }
    } catch (_error) {
        // Fall back to nulls if Cargo.toml is unavailable.
    }

    return profile;
}

async function main() {
    const { out, tag } = parseArgs();
    const { model, cores } = cpuInfo();
    const buildProfile = readCargoReleaseProfile();

    const manifest = {
        version: 1,
        project: "zaguan-blade",
        tag,
        recorded_at: new Date().toISOString(),
        environment: {
            commit: run("git rev-parse HEAD"),
            branch: run("git rev-parse --abbrev-ref HEAD"),
            working_tree_dirty: run("git status --short").length > 0,
            rust_version: run("rustc --version"),
            cargo_version: run("cargo --version"),
            bun_version: run("bun --version"),
            node_version: run("node --version"),
            os: run("uname -a"),
            cpu_model: model,
            cpu_packages: cores,
            total_memory_kb: parseInt(run("grep MemTotal /proc/meminfo | awk '{print $2}'") || "0", 10) || null,
        },
        build_profile: buildProfile,
        corpora: {
            // Hashes to be filled once corpora are pinned.
            tiny: null,
            medium: null,
            large_mixed: null,
            git_heavy: null,
            long_chat: null,
            ui_stress: null,
        },
        results: [] as unknown[],
    };

    mkdirSync(dirname(out), { recursive: true });
    writeFileSync(out, JSON.stringify(manifest, null, 2) + "\n");
    console.log(`Wrote performance manifest to ${out}`);
}

main().catch((e) => {
    console.error(e);
    process.exit(1);
});
