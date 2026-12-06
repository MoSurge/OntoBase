"""Byte vocabulary and mask assertions for the frozen LLGuidance interoperability fixture."""
from llguidance import LLMatcher


class BytesVocabulary:
    """One token per byte and one EOS, with no network tokenizer or model."""

    tokens = [bytes([b]) for b in range(256)] + [b"<eos>"]
    eos_token_id = 256
    bos_token_id = None
    special_token_ids = [eos_token_id]

    def __call__(self, data):
        return list(data.encode("utf-8") if isinstance(data, str) else data)


def require(condition, message):
    if not condition:
        raise AssertionError(message)


def check_masks(tokenizer, grammar, cases):
    problems = LLMatcher.validate_grammar_with_warnings(grammar, tokenizer)
    require(problems == (False, []), problems)
    base = LLMatcher(tokenizer, grammar, log_level=0)
    for label, wire, expected in cases:
        matcher = base.deep_copy()
        accepted = True
        for token in [*wire.encode("utf-8"), tokenizer.eos_token]:
            mask = matcher.compute_bitmask()
            if not mask[token // 8] & (1 << (token % 8)):
                accepted = False
                break
            require(matcher.consume_token(token), f"allowed token refused in {label}")
        require(not matcher.is_error(), matcher.get_error())
        require(accepted == expected, f"{label}: expected {expected}, got {accepted}")
        if accepted:
            require(matcher.is_stopped(), f"EOS did not terminate {label}")
        print(f"{label}: {'accepted through EOS' if accepted else 'masked'}")
