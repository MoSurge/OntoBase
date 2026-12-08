"""Byte vocabulary and mask assertions for the frozen LLGuidance interoperability fixture."""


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
