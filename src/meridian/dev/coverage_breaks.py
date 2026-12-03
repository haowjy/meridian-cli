"""Source edits for the coverage differences that can be probed mechanically."""

import ast
from dataclasses import dataclass


@dataclass(frozen=True)
class Point:
    line: int
    target: int | None = None

    def __str__(self) -> str:
        return str(self.line) if self.target is None else f"{self.line}->{self.target}"


@dataclass(frozen=True)
class Break:
    node: ast.expr | ast.stmt
    replacement: str
    description: str

    def apply(self, source: bytes) -> bytes:
        end_line, end_col = self.node.end_lineno, self.node.end_col_offset
        assert end_line is not None and end_col is not None
        # CPython's AST columns are UTF-8 byte offsets, not character offsets.
        lines = source.splitlines(keepends=True)
        return b"".join(
            [
                *lines[: self.node.lineno - 1],
                lines[self.node.lineno - 1][: self.node.col_offset],
                self.replacement.encode(),
                lines[end_line - 1][end_col:],
                *lines[end_line:],
            ]
        )


def _skip(node: ast.stmt) -> Break:
    return Break(node, "pass", "skip statement")


def _is_none(node: ast.expr) -> bool:
    return isinstance(node, ast.Constant) and node.value is None


def _edit(node: ast.stmt, point: Point) -> Break | None:
    target = point.target
    # A forced condition still evaluates the original expression. Replacing a call or
    # walrus with a constant also changes the path the working suite takes, so a
    # working test could fail for that reason and the break would read as kept.
    if isinstance(node, ast.If):
        test = ast.unparse(node.test)
        if target is None:
            return Break(node.test, f"not ({test})", "negate condition")
        enters_body = node.body[0].lineno <= target <= (node.body[0].end_lineno or target)
        forced = "False" if enters_body else "True"
        operator = "and" if enters_body else "or"
        return Break(node.test, f"({test}) {operator} {forced}", f"condition -> {forced}")
    if isinstance(node, (ast.For, ast.While)):
        if target is not None and target != node.body[0].lineno:
            return None  # Forcing a loop not to exit could hang the test.
        if isinstance(node, ast.For):
            return Break(node.iter, f"(({ast.unparse(node.iter)}), ())[1]", "skip loop body")
        return Break(node.test, f"({ast.unparse(node.test)}) and False", "skip loop body")
    if target is not None:
        return None
    if isinstance(node, ast.Return):
        if node.value is None or _is_none(node.value):
            return _skip(node)
        if isinstance(node.value, ast.Constant) and isinstance(node.value.value, bool):
            value = repr(not node.value.value)
        elif isinstance(node.value, ast.Tuple):
            value = "()"
        elif isinstance(node.value, ast.List):
            value = "[]"
        else:
            value = "None"
        return Break(node.value, value, f"return {value}")
    if isinstance(node, (ast.Assign, ast.AnnAssign)):
        value = node.value
        if value is None:
            return None
        targets = node.targets if isinstance(node, ast.Assign) else [node.target]
        names = {item.id for item in targets if isinstance(item, ast.Name)}
        if (
            not names
            or _is_none(value)
            or any(isinstance(item, ast.Name) and item.id in names for item in ast.walk(value))
        ):
            return _skip(node)
        if isinstance(value, ast.Constant) and isinstance(value.value, bool):
            return Break(value, repr(not value.value), "flip boolean assignment")
        if isinstance(value, (ast.List, ast.Dict, ast.Set, ast.Tuple)):
            empty = {ast.List: "[]", ast.Dict: "{}", ast.Set: "set()", ast.Tuple: "()"}
            return Break(value, empty[type(value)], "assign empty collection")
        return Break(value, "None", "assign None")
    if isinstance(
        node,
        (
            ast.Expr,
            ast.Raise,
            ast.AugAssign,
            ast.Break,
            ast.Continue,
            ast.Assert,
            ast.Import,
            ast.ImportFrom,
            ast.Delete,
        ),
    ):
        return _skip(node)
    return None


def plan_break(statements: list[ast.stmt], point: Point) -> Break | None:
    starting = [node for node in statements if node.lineno == point.line]
    if point.target is not None:
        # A one-line `if x: return y` starts two statements; the arc belongs to the `if`.
        starting = [node for node in starting if isinstance(node, (ast.If, ast.For, ast.While))]
    elif not starting:
        # A gap inside a multi-line simple statement. Never select an enclosing
        # function or block for a structural line such as an except header.
        starting = [
            node
            for node in statements
            if node.lineno <= point.line <= (node.end_lineno or node.lineno)
            and not any(isinstance(child, ast.stmt) for child in ast.iter_child_nodes(node))
        ]
    if not starting:
        return None
    # The outermost statement on the line: a one-line `if` is probed by its condition,
    # which its line coverage measures, not by a body that may never have run.
    return _edit(min(starting, key=lambda node: node.col_offset), point)
