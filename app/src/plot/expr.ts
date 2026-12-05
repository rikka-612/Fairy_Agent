/**
 * Safe recursive-descent math expression parser and evaluator.
 * No eval(), no new Function(), strict identifier whitelist using Map.
 */

export class ExprError extends Error {
  readonly pos: number;
  constructor(message: string, pos: number) {
    super(`${message} (at position ${pos})`);
    this.name = "ExprError";
    this.pos = pos;
  }
}

const MAX_EXPR_LEN = 256;
const MAX_DEPTH = 32;

type UnaryFn = (a: number) => number;
type MultiFn = (...args: number[]) => number;

const UNARY_FUNCS = new Map<string, UnaryFn>([
  ["sin", Math.sin],
  ["cos", Math.cos],
  ["tan", Math.tan],
  ["asin", Math.asin],
  ["acos", Math.acos],
  ["atan", Math.atan],
  ["sinh", Math.sinh],
  ["cosh", Math.cosh],
  ["tanh", Math.tanh],
  ["exp", Math.exp],
  ["ln", Math.log],
  ["log10", Math.log10],
  ["log2", Math.log2],
  ["sqrt", Math.sqrt],
  ["abs", Math.abs],
  ["floor", Math.floor],
  ["ceil", Math.ceil],
  ["round", Math.round],
  ["sign", Math.sign],
]);

const VARIADIC_FUNCS = new Map<string, { min: number; max: number; fn: MultiFn }>([
  [
    "log",
    {
      min: 1,
      max: 2,
      fn: (x: number, base?: number) => (base === undefined ? Math.log10(x) : Math.log(x) / Math.log(base)),
    },
  ],
  ["min", { min: 2, max: 8, fn: (...xs: number[]) => Math.min(...xs) }],
  ["max", { min: 2, max: 8, fn: (...xs: number[]) => Math.max(...xs) }],
]);

const CONSTANTS = new Map<string, number>([
  ["pi", Math.PI],
  ["e", Math.E],
]);

type TokenKind = "num" | "ident" | "op" | "lparen" | "rparen" | "comma" | "eof";

interface Token {
  kind: TokenKind;
  value: string;
  num?: number;
  pos: number;
}

function tokenize(src: string): Token[] {
  const tokens: Token[] = [];
  let i = 0;
  const n = src.length;

  while (i < n) {
    const ch = src[i];
    if (ch === " " || ch === "\t" || ch === "\n" || ch === "\r") {
      i++;
      continue;
    }

    // Number: digits or leading dot followed by digit
    if ((ch >= "0" && ch <= "9") || (ch === "." && i + 1 < n && src[i + 1] >= "0" && src[i + 1] <= "9")) {
      const start = i;
      let hasDot = false;
      while (i < n) {
        const c = src[i];
        if (c >= "0" && c <= "9") {
          i++;
        } else if (c === "." && !hasDot) {
          hasDot = true;
          i++;
        } else {
          break;
        }
      }
      // Scientific notation only when e/E is followed by optional +/- and at least one digit
      if (i < n && (src[i] === "e" || src[i] === "E")) {
        let j = i + 1;
        if (j < n && (src[j] === "+" || src[j] === "-")) j++;
        if (j < n && src[j] >= "0" && src[j] <= "9") {
          i = j;
          while (i < n && src[i] >= "0" && src[i] <= "9") i++;
        }
      }
      const raw = src.slice(start, i);
      const num = Number(raw);
      if (!Number.isFinite(num)) {
        throw new ExprError(`无效数字 "${raw}"`, start);
      }
      tokens.push({ kind: "num", value: raw, num, pos: start });
      continue;
    }

    // Identifier
    if ((ch >= "a" && ch <= "z") || (ch >= "A" && ch <= "Z") || ch === "_") {
      const start = i;
      i++;
      while (
        i < n &&
        ((src[i] >= "a" && src[i] <= "z") ||
          (src[i] >= "A" && src[i] <= "Z") ||
          (src[i] >= "0" && src[i] <= "9") ||
          src[i] === "_")
      ) {
        i++;
      }
      tokens.push({ kind: "ident", value: src.slice(start, i), pos: start });
      continue;
    }

    if (ch === "+" || ch === "-" || ch === "*" || ch === "/" || ch === "^") {
      tokens.push({ kind: "op", value: ch, pos: i });
      i++;
      continue;
    }
    if (ch === "(") {
      tokens.push({ kind: "lparen", value: ch, pos: i });
      i++;
      continue;
    }
    if (ch === ")") {
      tokens.push({ kind: "rparen", value: ch, pos: i });
      i++;
      continue;
    }
    if (ch === ",") {
      tokens.push({ kind: "comma", value: ch, pos: i });
      i++;
      continue;
    }

    throw new ExprError(`不支持的字符 "${ch}"`, i);
  }

  tokens.push({ kind: "eof", value: "", pos: n });
  return tokens;
}

export type CompiledExpr = (v: number) => number;

export function compileExpr(src: string, variable: "x" | "t" = "x"): CompiledExpr {
  if (typeof src !== "string" || !src.trim()) {
    throw new ExprError("表达式不能为空", 0);
  }
  if (src.length > MAX_EXPR_LEN) {
    throw new ExprError(`表达式过长（最多 ${MAX_EXPR_LEN} 字符）`, MAX_EXPR_LEN);
  }

  const tokens = tokenize(src);
  let idx = 0;
  let depth = 0;

  const peek = (): Token => tokens[idx];
  const consume = (): Token => tokens[idx++];

  function enter(): void {
    depth++;
    if (depth > MAX_DEPTH) {
      throw new ExprError("表达式嵌套过深", peek().pos);
    }
  }
  function leave(): void {
    depth--;
  }

  function parseAdd(): CompiledExpr {
    let left = parseMul();
    while (peek().kind === "op" && (peek().value === "+" || peek().value === "-")) {
      const op = consume().value;
      const right = parseMul();
      const l = left;
      const r = right;
      left = op === "+" ? (v) => l(v) + r(v) : (v) => l(v) - r(v);
    }
    return left;
  }

  function canStartImplicitMul(tok: Token): boolean {
    return tok.kind === "num" || tok.kind === "ident" || tok.kind === "lparen";
  }

  function parseMul(): CompiledExpr {
    let left = parseUnary();
    while (true) {
      const tok = peek();
      if (tok.kind === "op" && (tok.value === "*" || tok.value === "/")) {
        const op = consume().value;
        const right = parseUnary();
        const l = left;
        const r = right;
        left = op === "*" ? (v) => l(v) * r(v) : (v) => l(v) / r(v);
      } else if (canStartImplicitMul(tok)) {
        // Implicit multiplication binds at multiplicative precedence; RHS is powExpr
        // so `2x^2` => `2 * (x^2)` and `2sin(x)` => `2 * sin(x)`.
        const right = parsePow();
        const l = left;
        const r = right;
        left = (v) => l(v) * r(v);
      } else {
        break;
      }
    }
    return left;
  }

  function parseUnary(): CompiledExpr {
    const tok = peek();
    if (tok.kind === "op" && (tok.value === "+" || tok.value === "-")) {
      consume();
      enter();
      const operand = parseUnary();
      leave();
      return tok.value === "-" ? (v) => -operand(v) : operand;
    }
    return parsePow();
  }

  function parsePow(): CompiledExpr {
    const base = parsePrimary();
    if (peek().kind === "op" && peek().value === "^") {
      consume();
      enter();
      // Right-associative and allows unary exponent, e.g. `2^3^2` and `2^-x`.
      const exp = parseUnary();
      leave();
      return (v) => Math.pow(base(v), exp(v));
    }
    return base;
  }

  function parsePrimary(): CompiledExpr {
    const tok = peek();

    if (tok.kind === "num") {
      consume();
      const val = tok.num!;
      return () => val;
    }

    if (tok.kind === "lparen") {
      consume();
      enter();
      const inner = parseAdd();
      leave();
      if (peek().kind !== "rparen") {
        throw new ExprError("缺少右括号 ')'", peek().pos);
      }
      consume();
      return inner;
    }

    if (tok.kind === "ident") {
      consume();
      const name = tok.value;

      if (name === variable) {
        return (v) => v;
      }
      if (CONSTANTS.has(name)) {
        const c = CONSTANTS.get(name)!;
        return () => c;
      }

      const unaryFn = UNARY_FUNCS.get(name);
      const variadicFn = VARIADIC_FUNCS.get(name);
      if (unaryFn || variadicFn) {
        if (peek().kind !== "lparen") {
          throw new ExprError(`函数 "${name}" 后需要括号`, peek().pos);
        }
        consume();
        enter();
        const args: CompiledExpr[] = [];
        if (peek().kind !== "rparen") {
          args.push(parseAdd());
          while (peek().kind === "comma") {
            consume();
            args.push(parseAdd());
          }
        }
        if (peek().kind !== "rparen") {
          throw new ExprError(`函数 "${name}" 缺少右括号 ')'`, peek().pos);
        }
        consume();
        leave();

        if (unaryFn) {
          if (args.length !== 1) {
            throw new ExprError(`函数 "${name}" 需要 1 个参数，实际收到 ${args.length} 个`, tok.pos);
          }
          const a0 = args[0];
          return (v) => unaryFn(a0(v));
        }

        const spec = variadicFn!;
        if (args.length < spec.min || args.length > spec.max) {
          throw new ExprError(
            `函数 "${name}" 需要 ${spec.min}–${spec.max} 个参数，实际收到 ${args.length} 个`,
            tok.pos,
          );
        }
        return (v) => spec.fn(...args.map((a) => a(v)));
      }

      throw new ExprError(`不支持的标识符 "${name}"`, tok.pos);
    }

    throw new ExprError(tok.kind === "eof" ? "表达式意外结束" : `意外的符号 "${tok.value}"`, tok.pos);
  }

  const fn = parseAdd();
  if (peek().kind !== "eof") {
    throw new ExprError(`多余的符号 "${peek().value}"`, peek().pos);
  }
  return fn;
}
