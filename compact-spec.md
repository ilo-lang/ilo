INTRO: ilo is a prefix-notation language for AI agents. Every token is counted: generation + retries + context loading. This spec is the entire language in under 3K tokens.

FUNCTIONS: f x:n y:t>type;body. Params: name:type. Return: >type. Body: semicolon-separated, last expr returns. No return keyword. Script mode: bare statements auto-wrap in main. Comment: --.

TYPES: n=number(f64) t=text(string) b=bool _=any. L n=list R n t=result O n=optional M t n=map. Type after : in params, after > in return.

OPERATORS: Prefix preferred: +a b *a b -a b /a b >a b =a b !b. Nest outer-first: +*a b c=(a*b)+c. Infix available: a + b. Append: +=. Pipe: >>. Nil-coalesce: ?? x default (O only). Result unwrap: default-on-err r d (R only). Negate: !.

SPACING: Every token needs whitespace. 90"A" fails, write 90 "A". )2 fails, write ) 2. }rs fails, write } rs. This is the most common error.

PRINT: prnt x. fmt "{}" args. fmt2 value decimals (fmt2 3.14159 2 = 3.14). fmt "{:.1f}" x for 1 decimal.

LISTS: [1 2 3]. map {x> body} xs. flt {x> body} xs. fld {a x> body} xs init. sum xs. len xs. at xs i (0-indexed, negative from end). range start end. rev xs. srt xs. take n xs. slc xs start end. zip xs ys. flat xs.

HOF LAMBDAS: Brace form {x> body} — bare param, types inferred. Paren form (x:n>n;body) — typed. Use brace form for map/flt/fld. Space after > in braces: {x> >x 0} not {x>>x 0}.

MAPS: mmap (empty). mset m k v. mget m k (nil on miss). mget-or m k default. mhas m k. mkeys m. mvals m. mpairs m.

STRINGS: spl s sep. cat xs sep (join list). + a b (concat text). len s. has s sub. trm s. upr s. lwr s. num s (text to R n t). str x (to text).

MATH: abs min max mod fmod flr cel rou. rou x digits rounds to N dp. clamp x lo hi. pow b e. sqrt. Constants: pi tau e.

CONTROL FLOW: Ternary: ?h cond then else. Match: ?x{"lit":body;42:body;~v:ok-bind;^e:err-bind;_:else}. Loop: @x xs{body}. Early return: guard cond val (exits function). ret val (exits from any depth). Break: brk. Continue: cnt. Cleanup: defer expr (runs when the enclosing block exits — normal, ret, brk, cnt or error), errdefer expr (error exit only). Both are block-scoped and fire once per block entry, LIFO within a block; reserved, cannot be binding names.

RESULT: R ok-type err-type. Ok: ~v in match. Err: ^e in match. Unwrap mid-body: v=call!. Default: default-on-err (num s) 0. nil-coalesce: ?? opt-val default (O type only, not R).

ENV: env key > R t t. env-or key default > t. env-all > R (M t t) t.

FILES: rd path > R t t. rdl path > R (L t) t. wr path content. rdb path. wrl path lines.

NAMING: Lowercase identifiers `[a-z][a-z0-9]*(-[a-z0-9]+)*` (no capitals, no underscores). Prefer descriptive 4+ char single-word names (`total`, `count`, `item`, `rows`, `result`) to stay clear of short builtin names and avoid hyphen token splits. Lexer keywords (`fn def let var const if return true false nil type tool use wh ret brk cnt defer errdefer`) cannot be bindings (`ILO-P011`); builtin names shadow in value position.

KEY BUILTINS (3-char): abs at avg b64 cat cel cos det dot env exp fld flt fmt fmod frq get grp has hdr inv len log lst lwr map max min mod now num ord pi pow pst put rdb rdl rev rgx rng rnd rou run sin slc spl srt str sum tan tau tl trm unq upr wra wrl wro zip.

ERRORS: Diagnostics are JSON (`--json` / `-j`) with code (`ILO-XXXX`), message, span, and typed `fix_plan`. Common: `ILO-T004` undefined variable, `ILO-T006` arity mismatch, `ILO-P003` parse error, `ILO-P011` reserved keyword, `ILO-W030` contract (`req`/`ens`), `ILO-W051` undeclared effect, `ILO-W060` unhandled `R`.

ENGINE: Register bytecode VM (default), opt-in Cranelift JIT (`--jit`) & AOT (`ilo build`); tree interpreter is the reference oracle for `--cross-engine`. Use `--strict --sandbox --max-steps 100000` for fail-closed verification and execution.

EXAMPLES:
```ilo
-- Factorial & triangular number
fac n:n>n;<=n 1 1;*n fac -n 1
tri n:n>n;s=*n +n 1;/s 2
test fac { ok fac 5 120 }
test tri { ok tri 10 55 }
```
```ilo
-- Pipeline
main>n;sum flt {x> >x 10} map {x> *x x} (range 1 6)
```
```ilo
-- Safe divide
sdiv a:n b:n>n;=b 0 0;/a b
test sdiv { ok sdiv 10 2 5; ok sdiv 10 0 0 }
```
```ilo
-- Read env & format
prnt env-or "HOME" "/tmp"
prnt fmt "x={:.2f}" 3.14159
```
```ilo
-- Match, loop, and grade
pick x:t>n;?x{"a":1;"b":2;_:0}
grade x:n>t;?h >=x 90 "A" ?h >=x 80 "B" "C"
test pick { ok pick "a" 1; ok pick "z" 0 }
test grade { ok grade 95 "A"; ok grade 82 "B"; ok grade 70 "C" }
```
```ilo
-- Range loop
@i 0..5{prnt i}
```
