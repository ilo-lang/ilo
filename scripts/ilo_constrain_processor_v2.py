#!/usr/bin/env python3
"""
ilo constrain logits processor v2 for mlx-lm.

At each generation step:
1. Decode generated tokens to source text
2. Query `ilo constrain --mode completions` for valid next terminals
3. Mask logits to only allow tokens that could start one of those terminals

v2 fixes v1's BPE token boundary mismatch by precomputing which token IDs
are valid "start tokens" for each grammar terminal. A token is a valid start
if its decoded string is a prefix of the terminal string (or vice versa),
so multi-token terminals like `>=` (which might be `[>]` + `[=]` or `[>=]`)
are handled correctly.

Category terminals (ident, num, text) use strict character-class matching.
"""
import json, os, re, subprocess, tempfile
from collections import defaultdict

ILO_BIN = os.environ.get("ILO", "ilo")


class IloConstrainProcessorV2:
    """Callable logits processor for mlx-lm stream_generate."""

    def __init__(self, tokenizer, vocab_size, prompt_token_count=0):
        self.tokenizer = tokenizer
        self.vocab_size = vocab_size
        self.prompt_token_count = prompt_token_count

        # Precompute decoded string for every token id
        print(f"  constrain: building token map for {vocab_size} tokens...", flush=True)
        self.id_to_str = {}
        for tid in range(vocab_size):
            try:
                s = tokenizer.decode([tid])
            except Exception:
                s = ""
            # Strip BPE space markers
            self.id_to_str[tid] = s

        # Get grammar vocabulary from ilo constrain
        masks = json.loads(
            subprocess.check_output([ILO_BIN, "constrain", "--mode", "masks"], text=True)
        )
        self.grammar_vocab = masks["vocabulary"]
        fixed_terminals = [t for t in self.grammar_vocab
                          if t not in ("ident", "num", "text", "eof")]
        category_terminals = [t for t in self.grammar_vocab
                             if t in ("ident", "num", "text")]

        # Precompute: for each terminal, which token IDs are valid starts?
        self.terminal_to_start_ids = {}
        for term in fixed_terminals:
            start_ids = set()
            for tid, s in self.id_to_str.items():
                # A token is a valid start if:
                # - its decoded string (stripped) is a prefix of the terminal
                # - or the terminal is a prefix of its decoded string (multi-token)
                s_clean = s.lstrip()
                if not s_clean:
                    continue
                if term.startswith(s_clean) or s_clean.startswith(term):
                    start_ids.add(tid)
            self.terminal_to_start_ids[term] = start_ids

        # Precompute category token sets
        self.category_ids = {"ident": set(), "num": set(), "text": set()}
        for tid, s in self.id_to_str.items():
            s_clean = s.lstrip()
            if not s_clean:
                continue
            if re.match(r'^[a-z_]', s_clean):
                self.category_ids["ident"].add(tid)
            if re.match(r'^[0-9-]', s_clean):
                self.category_ids["num"].add(tid)
            if s_clean.startswith('"'):
                self.category_ids["text"].add(tid)

        # Whitespace tokens always allowed
        self.space_ids = set()
        for tid, s in self.id_to_str.items():
            if s.strip() == "" and s:  # pure space/newline
                self.space_ids.add(tid)

        # EOS tokens
        self.eos_ids = set()
        try:
            self.eos_ids = set(tokenizer.all_eos_ids) if hasattr(tokenizer, "all_eos_ids") else set()
        except Exception:
            pass
        if not self.eos_ids and hasattr(tokenizer, "eos_token_id") and tokenizer.eos_token_id is not None:
            self.eos_ids = {tokenizer.eos_token_id}

        # Summary
        total_fixed = sum(len(v) for v in self.terminal_to_start_ids.values())
        print(f"  constrain: {len(fixed_terminals)} terminals, {total_fixed} start IDs, "
              f"{len(self.category_ids['ident'])} ident, "
              f"{len(self.category_ids['num'])} num, "
              f"{len(self.category_ids['text'])} text tokens", flush=True)

    def _query_constrain(self, source_text):
        """Query ilo constrain for valid terminals at end of source_text."""
        if not source_text:
            content, line, col = "", 1, 1
        else:
            content = source_text
            lines = content.split("\n")
            line = len(lines)
            col = len(lines[-1]) + 1
        with tempfile.NamedTemporaryFile("w", suffix=".@", delete=False) as f:
            f.write(content)
            path = f.name
        try:
            out = subprocess.check_output(
                [ILO_BIN, "constrain", "--mode", "completions",
                 "--file", path, "--line", str(line), "--col", str(col)],
                text=True, stderr=subprocess.DEVNULL, timeout=5)
            d = json.loads(out)
            return d.get("validTokens", [])
        except Exception:
            return None  # can't constrain — allow everything
        finally:
            os.unlink(path)

    def __call__(self, tokens, logits):
        """mlx-lm logits_processor: (tokens, logits) -> modified logits."""
        import mlx.core as mx

        # Only constrain generated tokens, not the prompt
        toks = tokens.tolist() if hasattr(tokens, "tolist") else list(tokens)
        gen_tokens = toks[self.prompt_token_count:]
        if not gen_tokens:
            return logits  # nothing generated yet

        # Decode to source text
        text = self.tokenizer.decode(gen_tokens)

        # Query ilo constrain
        valid = self._query_constrain(text)
        if valid is None:
            return logits  # can't constrain this step

        # Build allowed token set
        allowed = set()
        for term in valid:
            if term == "eof":
                allowed |= self.eos_ids
            elif term in self.category_ids:
                allowed |= self.category_ids[term]
            elif term in self.terminal_to_start_ids:
                allowed |= self.terminal_to_start_ids[term]

        # Always allow whitespace
        allowed |= self.space_ids

        if not allowed:
            return logits  # nothing valid — don't constrain

        # Apply mask
        # Squeeze batch dim if present
        if logits.ndim > 1:
            logits_1d = logits[0]
        else:
            logits_1d = logits
        vocab = logits_1d.shape[0]

        allowed_arr = mx.array(sorted(a for a in allowed if 0 <= a < vocab))
        if allowed_arr.size == 0:
            return logits

        allow_mask = mx.zeros((vocab,), dtype=mx.bool_)
        allow_mask[allowed_arr] = True
        neg = mx.full((vocab,), -1e9)
        masked_1d = mx.where(allow_mask, logits_1d, neg)

        if logits.ndim > 1:
            return mx.expand_dims(masked_1d, 0)
        return masked_1d
