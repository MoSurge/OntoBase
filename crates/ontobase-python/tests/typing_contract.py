"""Compare the installed native extension against its distributed stub, in both directions."""
import ast
import inspect
import sys
from pathlib import Path

from ontobase import __version__, _native


def parameters(node):
    """Read the Python call convention without evaluating stub annotations."""
    args = node.args
    positionals = [*args.posonlyargs, *args.args]
    defaults = [inspect.Parameter.empty] * (len(positionals) - len(args.defaults))
    defaults.extend(ast.literal_eval(item) for item in args.defaults)
    result = []
    for index, (param, default) in enumerate(zip(positionals, defaults, strict=True)):
        kind = (inspect.Parameter.POSITIONAL_ONLY if index < len(args.posonlyargs)
                else inspect.Parameter.POSITIONAL_OR_KEYWORD)
        result.append(inspect.Parameter(param.arg, kind, default=default))
    if args.vararg:
        result.append(inspect.Parameter(args.vararg.arg, inspect.Parameter.VAR_POSITIONAL))
    for param, value in zip(args.kwonlyargs, args.kw_defaults, strict=True):
        default = inspect.Parameter.empty if value is None else ast.literal_eval(value)
        result.append(inspect.Parameter(param.arg, inspect.Parameter.KEYWORD_ONLY, default=default))
    if args.kwarg:
        result.append(inspect.Parameter(args.kwarg.arg, inspect.Parameter.VAR_KEYWORD))
    return result


def check(stub):
    versions = [node for node in ast.parse(stub).body if isinstance(node, ast.AnnAssign)
                and isinstance(node.target, ast.Name) and node.target.id == "__version__"]
    assert len(versions) == 1 and ast.unparse(versions[0].annotation) == "str"
    assert isinstance(_native.__version__, str) and _native.__version__ == __version__
    definitions = {node.name: node for node in ast.parse(stub).body
                   if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef))
                   and not node.name.startswith("_")}
    exports = {key for key in vars(_native) if not key.startswith("_")}
    assert exports == definitions.keys(), (exports, list(definitions))
    count = 0
    for name, node in definitions.items():
        cls = getattr(_native, name)
        assert inspect.isclass(cls) and isinstance(node, ast.ClassDef), name
        methods = {item.name: item for item in node.body if isinstance(item, ast.FunctionDef)}
        runtime = {key for key in vars(cls) if not key.startswith("_")}
        assert runtime == {key for key in methods if not key.startswith("_")}, (name, runtime, methods.keys())
        if name == "Origin":
            # PyO3 exposes a cosmetic () signature on a type with no tp_new.
            # The Never parameter in the stub makes construction uncallable.
            args = methods.pop("__new__").args.posonlyargs
            assert len(args) == 2 and isinstance(args[1].annotation, ast.Name)
            assert args[1].annotation.id == "_Never"
            for arguments in ((), (object(),)):
                try:
                    cls(*arguments)
                except TypeError:
                    pass
                else:
                    raise AssertionError("host-only Origin became constructible")
        else:
            expected = parameters(methods.pop("__init__"))[1:]
            assert list(inspect.signature(cls).parameters.values()) == expected, (name, expected)
        count += 1
        for key, method in methods.items():
            actual = list(inspect.signature(getattr(cls, key)).parameters.values())
            want = parameters(method)
            assert actual == want, (name, key, actual, want)
            count += 1
    return len(exports), count


if __name__ == "__main__":
    module = Path(_native.__file__).resolve()
    assert module.is_relative_to(Path(sys.prefix).resolve()), module
    assert (module.parent / "py.typed").is_file()
    text = (module.parent / "_native.pyi").read_text(encoding="utf-8")
    classes, calls = check(text)
    for old, new in (("message: str", "payload: str"), ("def cancel(", "def revoked("),
                     ("class Database:", "class Other:"), ("__version__: str", "__version__: int")):
        assert old in text
        try:
            check(text.replace(old, new, 1))
        except AssertionError:
            pass
        else:
            raise AssertionError(f"unchecked signature or export drift: {old}")
    print(f"native exports={classes} constructors_and_methods={calls} drift_rejected=4/4 origin_negative=2/2")
