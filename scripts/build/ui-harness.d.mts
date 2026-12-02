/** Diagnostic entry returned by `countDisallowedTsComments` and `countDisallowedRustComments`. */
export interface CommentViolation {
  readonly line: number;
  readonly kind: string;
}

/** Check a single UI TypeScript/TSX module via Vite OXC `parseAst` and return educator diagnostics. */
export function checkUiSource(text: string, relFile: string): Promise<string[]>;

/** Count disallowed implementation comments in a TypeScript/TSX module using OXC `parseAst`. */
export function countDisallowedTsComments(text: string, relFile: string): Promise<CommentViolation[]>;

/** Scan a Rust source file lexically and return disallowed non-doc implementation comments. */
export function countDisallowedRustComments(text: string): CommentViolation[];
