"""Embedded OntoBase ontology database."""
from ._native import __version__ as __version__
from .sdk import (
    AsyncOntoBase as AsyncOntoBase,
    ConsistencyView as ConsistencyView,
    OntoBase as OntoBase,
    OntoBaseError as OntoBaseError,
    ShapeViolation as ShapeViolation,
)

__all__: list[str] = ["AsyncOntoBase", "ConsistencyView", "OntoBase", "OntoBaseError", "ShapeViolation"]
