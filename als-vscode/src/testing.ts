/** Finding tests in a file and reading what `adesh test` prints. No VS Code API here, so it can be tested alone. */

export interface FoundTest {
    /** The name `adesh test` reports: `group::name` inside a group. */
    name: string;
    line: number;
    character: number;
}

export interface TestResult {
    name: string;
    status: 'passed' | 'failed' | 'skipped';
    milliseconds?: number;
    message?: string;
}

/** Same length as the source, with comments and text blanked out. */
function withoutTextAndComments(source: string): string {
    return source.replace(
        /\/\*[\s\S]*?\*\/|\/\/[^\n]*|#(?!\[)[^\n]*|\br"[^"]*"|"(?:[^"\\]|\\[\s\S])*"|`(?:[^`\\]|\\[\s\S])*`|'(?:[^'\\\n]|\\.)'/g,
        text => text.replace(/[^\n]/g, ' '),
    );
}

export function findTests(source: string): FoundTest[] {
    const tests: FoundTest[] = [];
    const groups: { name: string; depth: number }[] = [];
    let depth = 0;
    let line = 0;
    const pattern = /\btest\s+(?:async\s+)?fn\s+([A-Za-z_]\w*)|\btest\s+([A-Za-z_]\w*)\s*\{|[{}\n]/g;
    const code = withoutTextAndComments(source);
    for (let match = pattern.exec(code); match; match = pattern.exec(code)) {
        const [text, test, group] = match;
        if (test) {
            const at = match.index + text.length - test.length;
            const start = code.lastIndexOf('\n', at) + 1;
            tests.push({
                name: [...groups.map(g => g.name), test].join('::'),
                line: line + (text.match(/\n/g)?.length ?? 0),
                character: at - start,
            });
        } else if (group) {
            depth += 1;
            groups.push({ name: group, depth });
        } else if (text === '{') {
            depth += 1;
        } else if (text === '}') {
            if (groups.at(-1)?.depth === depth) { groups.pop(); }
            depth -= 1;
        }
        for (let i = match.index; i < match.index + text.length; i++) {
            if (code[i] === '\n') { line += 1; }
        }
    }
    return tests;
}

export function parseTestOutput(output: string): TestResult[] {
    const results: TestResult[] = [];
    let failed: TestResult | undefined;
    for (const line of output.replace(/\x1b\[[0-9;]*m/g, '').split(/\r?\n/)) {
        const match = /^(PASS|FAIL|PANIC|TIMEOUT|IGNORED)\s+(\S+)(?: \.\.\.)?(?: ok)?(?: \(([\d.]+)(s|ms|µs)\))?(?: - (.*))?$/.exec(line);
        if (match) {
            const [, status, name, amount, unit, message] = match;
            const scale = unit === 's' ? 1000 : unit === 'ms' ? 1 : 0.001;
            const result: TestResult = {
                name,
                status: status === 'PASS' ? 'passed' : status === 'IGNORED' ? 'skipped' : 'failed',
                milliseconds: amount === undefined ? undefined : Number(amount) * scale,
                message,
            };
            results.push(result);
            failed = result.status === 'failed' ? result : undefined;
        } else if (!line.trim() || line.startsWith('Test Summary')) {
            failed = undefined;
        } else if (failed) {
            failed.message = `${failed.message ?? ''}\n${line}`.trim();
        }
    }
    return results;
}
