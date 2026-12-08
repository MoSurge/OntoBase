"""Accept or mask each unchanged CHK-08 document with the pinned official matcher."""

from importlib.metadata import version
from pathlib import Path
import sys

from llguidance import LLMatcher, LLTokenizer, TokenizerWrapper

sys.path.insert(0, str(Path(__file__).with_name("preflight")))
from llguidance_probe import BytesVocabulary, require


def main():
    require(version("llguidance") == "1.9.1", "install the pinned LLGuidance wheel")
    source = sys.stdin.buffer
    grammar = source.read(int(source.readline())).decode("utf-8")
    tokenizer = LLTokenizer(TokenizerWrapper(BytesVocabulary()), slices=[])
    diagnostics = LLMatcher.validate_grammar_with_warnings(grammar, tokenizer)
    require(diagnostics == (False, []), diagnostics)
    base = LLMatcher(tokenizer, grammar, log_level=0)
    # Read all input before emitting results so writing to a full pipe cannot
    # block the parent while it is still supplying case data.
    results = []
    for line in source:
        label, wire = line.rstrip(b"\r\n").split(b"\t", 1)
        tokens = [*wire, tokenizer.eos_token]
        matcher = base.deep_copy()
        passed = matcher.validate_tokens(tokens) == len(tokens)
        require(not matcher.is_error(), matcher.get_error())
        results.append(f"{label.decode('ascii')}\t{str(passed).lower()}")
    print("\n".join(results))


if __name__ == "__main__":
    main()
