import { describe, expect, test } from 'vitest';
import {
  checkUiSource,
  countDisallowedRustComments,
  countDisallowedTsComments,
} from '../../scripts/build/ui-harness.mjs';

describe('Vite OXC AST UI and comment harness gates', () => {
  test('catches aliased Tauri invoke, useSyncExternalStore, console.log, and dangerouslySetInnerHTML outside ui/src/bus/', async () => {
    const badComponent = `
      import { useSyncExternalStore as subStore } from 'react';
      import { invoke as callCore, Channel as CoreChan } from '@tauri-apps/api/core';
      export function BadView() {
        const snap = subStore(() => () => {}, () => 1);
        console.log(snap);
        const ch = new CoreChan();
        void callCore('ping', { ch });
        return <div dangerouslySetInnerHTML={{ __html: '<b>x</b>' }} />;
      }
    `;
    const problems = await checkUiSource(badComponent, 'ui/src/pages/BadView.tsx');
    expect(problems.some((p) => p.includes('forbidden IPC import'))).toBe(true);
    expect(problems.some((p) => p.includes('useSyncExternalStore'))).toBe(true);
    expect(problems.some((p) => p.includes('invoke()'))).toBe(true);
    expect(problems.some((p) => p.includes('new Channel()'))).toBe(true);
    expect(problems.some((p) => p.includes('console.log'))).toBe(true);
    expect(problems.some((p) => p.includes('dangerouslySetInnerHTML'))).toBe(true);
    expect(problems.every((p) => p.includes('Fix:'))).toBe(true);

    const allowedBus = `
      import { invoke, Channel } from '@tauri-apps/api/core';
      import { useSyncExternalStore } from 'react';
      /** Allowed inside ui/src/bus/. */
      export function useBusVal(sub: (cb: () => void) => () => void) {
        const ch = new Channel();
        void invoke('ok', { ch });
        return useSyncExternalStore(sub, () => 1);
      }
    `;
    expect(await checkUiSource(allowedBus, 'ui/src/bus/ok.ts')).toEqual([]);
  });

  test('allows contract JSDoc on exported TypeScript declarations and rejects inline // or /* */ excuse comments', async () => {
    const cleanTs = `
      /** Public contract JSDoc on an exported function. */
      export function greet(url = 'https://zuzalu.org/a//b'): string {
        void Promise.resolve().catch(() => {
          // dropped: intentional best-effort UI telemetry
        });
        return url;
      }
    `;
    expect(await countDisallowedTsComments(cleanTs, 'ui/src/clean.ts')).toEqual([]);

    const sloppyTs = `
      // inline excuse comment
      function helper() {
        /* block excuse */
        return 1;
      }
      export { helper };
    `;
    const hits = await countDisallowedTsComments(sloppyTs, 'ui/src/sloppy.ts');
    expect(hits).toHaveLength(2);
  });

  test('lexes Rust doc-comments, raw strings, URLs, and dropped directives without false positives', () => {
    const cleanRust = [
      '//! Module contract doc-comment.',
      '/// Item contract doc-comment with URL https://example.com//path.',
      'pub fn check() -> &\'static str {',
      '    let raw = r#"// not a comment /* also not */"#;',
      '    let _ = raw.len(); // dropped: length is side-effect free',
      '    "https://plc.zuzalu.ink"',
      '}',
    ].join('\n');
    expect(countDisallowedRustComments(cleanRust)).toEqual([]);

    const sloppyRust = [
      'pub fn work() {',
      '    // TODO: hack around race',
      '    /* nested /* block */ comment */',
      '}',
    ].join('\n');
    const hits = countDisallowedRustComments(sloppyRust);
    expect(hits).toHaveLength(2);
  });
});
