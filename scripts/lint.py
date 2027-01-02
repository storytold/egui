#!/usr/bin/env python3
"""
Runs custom linting on Rust code.
"""

import argparse
import functools
import os
import re
import sys
from typing import NamedTuple

# The start of a comment, or a whole string or character literal. A lifetime does not match.
LITERAL = re.compile(
    r"//[^\n]*"
    r"|/\*"
    r'|\b[bc]?r(#*)".*?"\1'
    r'|"(?:\\.|[^"\\])*"'
    r"|'(?:\\(?:x[0-9a-fA-F]{2}|u\{[^}]*\}|.)|[^\\'\n])'",
    re.DOTALL,
)

# Items and statements that end at a semicolon, also when they contain a block.
ENDS_AT_SEMICOLON = re.compile(
    r"(?:let|static|type|use)\b|const\s+(?!(?:async|extern|fn|unsafe)\b|\{)"
)

# Items and statements that end with their block. They can also end at a semicolon.
ENDS_AT_BLOCK = re.compile(
    r"(?:async|const|enum|extern|fn|for|if|impl|loop|match|mod|struct|trait|union|unsafe|while)\b"
    r"|\{"
    r"|[\w:]+\s*!\s*(?:\w+\s*)?\{"
)

# Macros whose content is compiled under conditions that are not `#[cfg(…)]` attributes.
CONDITIONAL_MACRO = re.compile(
    r"\b(?:cfg_if|cfg_select|macro_rules)\s*!\s*(?:\w+\s*)?(?=[({\[])"
)

# Attributes that make a function a test or benchmark, e.g. `#[test]` and `#[tokio::test(…)]`.
TEST_ATTRIBUTE = re.compile(r"\s*(?:\w+\s*::\s*)*\w*(?:test|bench)\s*(?:\(|$)")

# Calls that round a number, that return a size or a rounded number, and that limit a number.
ROUND_CALLS = {"ceil", "floor", "round", "round_ties_even", "trunc"}
SIZE_CALLS = ROUND_CALLS | {"height", "width"}
LIMIT_CALLS = {"at_most", "clamp", "min"}
FLOAT_MATH = re.compile(
    r"\d\.\d|\bas\s+f(?:32|64)\b|\.\s*(?:" + "|".join(sorted(SIZE_CALLS)) + r")\s*\("
)


def blank(text):
    """Replaces everything except line breaks by spaces, so that positions stay the same."""
    return re.sub(r"[^\n]", " ", text)


def blank_literals(text):
    """
    Returns the text without comments and literals, and the text without comments only.

    Positions in both are the same as in `text`.
    """
    code = []
    with_literals = []
    pos = 0
    while match := LITERAL.search(text, pos):
        start, end = match.span()
        is_comment = match.group().startswith("/")
        if match.group() == "/*":
            depth = 1
            while depth > 0:
                # Block comments in Rust can contain other block comments.
                delimiter = re.compile(r"/\*|\*/").search(text, end)
                if delimiter is None:
                    end = len(text)
                    break
                depth += 1 if delimiter.group() == "/*" else -1
                end = delimiter.end()
        blanked = blank(text[start:end])
        code += [text[pos:start], blanked]
        with_literals += [text[pos:start], blanked if is_comment else text[start:end]]
        pos = end
    code.append(text[pos:])
    with_literals.append(text[pos:])
    return "".join(code), "".join(with_literals)


def parse_cfg(text):
    """
    Parses the condition of a `cfg` attribute.

    `all(test, feature = "a")` is `("all", ("test",), ("feature", "a"))`.
    Returns `None` if the text is not a condition.
    """
    tokens = re.findall(r'\w+|"[^"]*"|[(),=]', text)

    def parse():
        name = tokens.pop(0)
        if tokens and tokens[0] == "=":
            tokens.pop(0)
            value = tokens.pop(0).strip('"')
            if tokens and tokens[0] == "(":
                # The arguments of a macro, e.g. `doc = include_str!("a.md")`
                tokens.insert(0, value)
                parse()
            return (name, value)
        if tokens and tokens[0] == "(":
            tokens.pop(0)
            arguments = []
            while tokens[0] != ")":
                arguments.append(parse())
                if tokens[0] == ",":
                    tokens.pop(0)
            tokens.pop(0)
            return (name, *arguments)
        return (name,)

    try:
        return parse()
    except IndexError:
        return None


def attribute_condition(attribute):
    """
    The condition that a parsed `cfg` or `cfg_attr` attribute puts on its item, or `None`.

    `cfg_attr(unix, cfg(test))` is `any(not(unix), test)`.
    """
    name, *arguments = attribute
    if not arguments or isinstance(arguments[0], str):
        return None
    if name == "cfg":
        return arguments[0]
    if name == "cfg_attr":
        nested = [attribute_condition(argument) for argument in arguments[1:]]
        nested = [condition for condition in nested if condition is not None]
        if nested:
            return ("any", ("not", arguments[0]), ("all", *nested))
    return None


def cfg_text(condition):
    name, *arguments = condition
    if arguments and isinstance(arguments[0], str):
        return f'{name} = "{arguments[0]}"'
    if arguments:
        return f"{name}({', '.join(cfg_text(argument) for argument in arguments)})"
    return name


def has_feature(condition):
    """Does the condition depend on a cargo feature?"""
    return condition[0] == "feature" or any(
        isinstance(argument, tuple) and has_feature(argument)
        for argument in condition[1:]
    )


def cfg_parts(condition):
    """The conditions that must all be true for `condition` to be true."""
    if condition[0] == "all":
        return {part for argument in condition[1:] for part in cfg_parts(argument)}
    return {condition}


def cfg_atoms(condition):
    """The parts of a condition that are not `all`, `any` or `not`, in their order."""
    name, *arguments = condition
    if name not in ("all", "any", "not") or any(isinstance(a, str) for a in arguments):
        return [condition]
    return [atom for argument in arguments for atom in cfg_atoms(argument)]


def cfg_value(condition, values):
    """Is the condition true? `None` if that depends on atoms that are not in `values`."""
    name, *arguments = condition
    if name not in ("all", "any", "not") or any(isinstance(a, str) for a in arguments):
        return values.get(condition)
    results = [cfg_value(argument, values) for argument in arguments]
    if name == "not":
        results = [None if result is None else not result for result in results]
    decisive = name == "any"
    if decisive in results:
        return decisive
    return None if None in results else not decisive


def enabled_by(feature, features):
    """All features that a feature enables, directly or through other features."""
    enabled = set()
    pending = [feature]
    while pending:
        for name in features.get(pending.pop(), ()):
            if name not in enabled:
                enabled.add(name)
                pending.append(name)
    return enabled


def cfg_implies(known, condition, features):
    """
    Is `condition` always true where all conditions in `known` are true?

    `features` maps each cargo feature to the features that it enables.
    Returns `None` if there are too many different conditions to decide it.
    """
    if condition in known:
        return True

    # Search for a combination in which `known` is true and `condition` is false.
    rules = [*sorted(known, key=repr), ("not", condition)]
    atoms = list(dict.fromkeys(atom for rule in rules for atom in cfg_atoms(rule)))
    if len(atoms) > 12:
        return None
    for atom in atoms:
        if atom[0] == "feature" and len(atom) == 2:
            enabled = enabled_by(atom[1], features)
            rules += [
                ("any", ("not", atom), other)
                for other in atoms
                if other[0] == "feature" and len(other) == 2 and other[1] in enabled
            ]
    rules = ("all", *rules)

    def is_possible(values):
        result = cfg_value(rules, values)
        if result is not None:
            return result
        atom = next(atom for atom in atoms if atom not in values)
        return any(is_possible({**values, atom: value}) for value in (True, False))

    return not is_possible({})


def enabled_features(filepath):
    """Maps each cargo feature of the crate that contains the file to the features that it enables."""
    folder = os.path.dirname(os.path.abspath(filepath))
    while not os.path.isfile(os.path.join(folder, "Cargo.toml")):
        parent = os.path.dirname(folder)
        if parent == folder:
            return {}
        folder = parent
    return manifest_features(os.path.join(folder, "Cargo.toml"))


@functools.lru_cache(maxsize=None)
def manifest_features(manifest_path):
    with open(manifest_path, encoding="utf-8") as f:
        return parse_features(f.read())


def parse_features(manifest):
    manifest = re.sub(r"#[^\n]*", "", manifest)
    section = re.search(
        r"^\s*\[\s*features\s*\]\s*$(.*?)(?=^\s*\[|\Z)",
        manifest,
        re.DOTALL | re.MULTILINE,
    )
    if section is None:
        return {}
    optional_dependencies = re.findall(
        r"""^\s*["']?([\w-]+)["']?\s*=\s*\{[^}]*\boptional\s*=\s*true""",
        manifest,
        re.MULTILINE,
    )
    optional_dependencies += [
        name
        for name, table in re.findall(
            r"""^[ \t]*\[[ \t]*(?:target\.(?:"[^"]+"|'[^']+'|[\w-]+)\s*\.\s*)?"""
            r"""(?:build-)?dependencies\s*\.\s*["']?([\w-]+)["']?[ \t]*\][ \t]*$"""
            r"""(.*?)(?=^\s*\[|\Z)""",
            manifest,
            re.DOTALL | re.MULTILINE,
        )
        if re.search(r"^[ \t]*optional[ \t]*=[ \t]*true[ \t]*$", table, re.MULTILINE)
    ]
    return {
        # `"name/feature"` also enables the feature `name` of an optional dependency.
        name: [
            other
            for other, slash in re.findall(
                r"""["']([\w+.-]+)(/[^"']*)?["']""", enabled
            )
            if not slash or other in optional_dependencies
        ]
        for name, enabled in re.findall(
            r"""^\s*["']?([\w+.-]+)["']?\s*=\s*\[(.*?)\]""",
            section.group(1),
            re.DOTALL | re.MULTILINE,
        )
    }


def is_test_path(filepath):
    """Does the path belong to code that is only compiled for tests?"""
    folders = re.split(r"[\\/]", filepath)
    return "tests" in folders[:-1] or folders[-1] == "tests.rs"


class Binding(NamedTuple):
    """Names that a `let` or a parameter declares. All positions are spans in the code."""

    names: set
    pattern: tuple  # The whole pattern of the `let` with its type, or the name of the parameter
    # The expression that supplies the names, empty without an initializer.
    # The value of a parameter is not known: its own name stands for it.
    value: tuple
    function: tuple
    scope: tuple  # Where the names are visible


class RustFile:
    """The brackets, modules, `cfg` attributes and variables of a Rust file."""

    def __init__(self, filepath, text):
        self.code, with_literals = blank_literals(text)
        self.closing = {}
        self.opening = {}
        self.braces = []
        stack = []
        for match in re.finditer(r"[()\[\]{}]", self.code):
            if match.group() in "([{":
                stack.append(match.start())
            elif stack:
                start = stack.pop()
                self.closing[start] = match.start()
                self.opening[match.start()] = start
                if match.group() == "}":
                    self.braces.append((start, match.start()))

        # Inner braces come before the braces around them.
        modules = {
            match.end() - 1 for match in re.finditer(r"\bmod\s+\w+\s*\{", self.code)
        }
        self.modules = [span for span in self.braces if span[0] in modules]

        self.conditions = []
        self.dead_code_spans = []
        self.test_spans = []
        for match in re.finditer(r"#(!?)\s*\[", self.code):
            start = match.end() - 1
            end = self.closing.get(start, len(self.code))
            attribute = with_literals[start + 1 : end]
            allows_dead_code = re.search(
                r"\b(?:allow|expect)\s*\([^)]*\b(?:dead_code|unused)\b", attribute
            )
            parsed = (
                parse_cfg(attribute)
                if re.match(r"\s*cfg(?:_attr)?\s*\(", attribute)
                else None
            )
            condition = attribute_condition(parsed) if parsed else None
            is_test = TEST_ATTRIBUTE.match(attribute) or (
                parsed
                and parsed[0] == "cfg_attr"
                and any(nested[0].endswith(("test", "bench")) for nested in parsed[2:])
            )
            if condition is None and not allows_dead_code and not is_test:
                continue
            if match.group(1):
                span = self.brace_around(match.start()) or (0, len(self.code))
            else:
                span = (match.start(), self.item_end(end + 1))
            if allows_dead_code:
                self.dead_code_spans.append(span)
            if is_test:
                self.test_spans.append(span)
            if condition is not None:
                self.conditions.append((span, cfg_parts(condition)))

        self.functions = [
            (match.start(), self.item_end(match.start()))
            for match in re.finditer(r"\bfn\s+\w+", self.code)
        ]

        if is_test_path(filepath):
            self.conditions.append(((0, len(self.code)), {("test",)}))

    def line_nr(self, pos):
        return self.code.count("\n", 0, pos) + 1

    def brace_around(self, pos):
        return next((span for span in self.braces if span[0] < pos < span[1]), None)

    def function_around(self, pos):
        return next((s for s in reversed(self.functions) if s[0] <= pos < s[1]), None)

    def modules_around(self, pos):
        """The modules that contain the position, the innermost first. `None` is the file."""
        return [span for span in self.modules if span[0] < pos < span[1]] + [None]

    def conditions_at(self, pos):
        """The conditions under which the code at the position is compiled."""
        return {
            part
            for (start, end), parts in self.conditions
            if start <= pos < end
            for part in parts
        }

    def item_end(self, pos):
        """The end of the item, statement, field or match arm that starts at the position."""
        while attribute := re.compile(r"\s*#\s*\[").match(self.code, pos):
            pos = self.closing.get(attribute.end() - 1, len(self.code)) + 1
        prefix = re.compile(r"\s*(?:pub\b\s*(?:\([^)]*\))?\s*|'\w+\s*:\s*)?")
        pos = prefix.match(self.code, pos).end()
        has_condition = re.compile(r"(?:for|if|match|while)\b").match(self.code, pos)

        ends_at_semicolon = ENDS_AT_SEMICOLON.match(self.code, pos) is not None
        ends_at_block = (
            not ends_at_semicolon and ENDS_AT_BLOCK.match(self.code, pos) is not None
        )
        ends_at_comma = not ends_at_semicolon and not ends_at_block

        while match := re.compile(r"[()\[\]{};,]|=>").search(self.code, pos):
            token = match.group()
            pos = match.end()
            if token in ")]}":
                return match.start()
            elif token in "([{":
                pos = self.closing.get(match.start(), len(self.code)) + 1
                if token == "{" and ends_at_block:
                    continues = re.compile(r"\s*(?:else\b|[.?])").match(self.code, pos)
                    if has_condition and not continues:
                        continues = self.condition_continues(match.start(), pos)
                    if not continues:
                        return pos
            elif token == "=>":
                # The block of a match arm ends the arm.
                ends_at_block = ends_at_block or ends_at_comma
            elif token == ";" or ends_at_comma:
                return pos
        return len(self.code)

    def condition_continues(self, start, end):
        """Whether this block is part of a condition or pattern."""
        before = self.code[max(0, start - 100) : start]
        return re.search(
            r"(?:\b(?:if|in|match|while)|[=&|!+*/-])\s*(?:(?:const|loop|unsafe)\s*)?$",
            before,
        ) or re.compile(r"\s*(?:in\b|[=|.?]|&&)").match(self.code, end)

    def path_before(self, pos):
        """The names of the path in front of the position: `["super", "a"]` for `super::a::name`."""
        names = []
        while match := re.compile(r"(\w+)\s*::\s*$").search(
            self.code, max(0, pos - 200), pos
        ):
            names.insert(0, match.group(1))
            pos = match.start()
        return names

    def value_end(self, pos, ends):
        """The position of the next character in `ends`, or of the end of the brackets around `pos`."""
        while match := re.compile(r"[()\[\]{};,]|&&").search(self.code, pos):
            token = match.group()
            if token == "{" and token in ends:
                after = self.closing.get(match.start(), len(self.code)) + 1
                if self.condition_continues(match.start(), after):
                    pos = after
                    continue
            if token in ends or token in ")]}":
                return match.start()
            pos = match.end()
            if token in "([{":
                pos = self.closing.get(match.start(), len(self.code)) + 1
        return len(self.code)

    def tuple_parts(self, start, end):
        """The spans of the parts of a tuple or array, or `None` if the code is something else."""
        start = re.compile(r"\s*").match(self.code, start, end).end()
        close = self.closing.get(start, end)
        if close >= end or self.code[start] == "{":
            return None
        # A pattern can have a type behind it.
        if not re.compile(r"\s*(?::(?!:)[^=]*)?$").match(self.code, close + 1, end):
            return None
        parts = []
        pos = start + 1
        while pos < close:
            part = (pos, self.value_end(pos, ","))
            if self.code[slice(*part)].strip():
                parts.append(part)
            pos = part[1] + 1
        return parts

    def match_pattern(self, pattern, value):
        """
        Pairs the names of a pattern with the spans of the expressions that supply them.

        `(a, (b, c))` and `(x, (y, z))` are the pairs `a` and `x`, `b` and `y`, and `c` and `z`.
        Where the parts are not clear, all names belong to the whole expression.
        """
        patterns = self.tuple_parts(*pattern)
        values = self.tuple_parts(*value)
        if patterns is not None and values is not None:
            texts = [self.code[slice(*part)].strip() for part in patterns]
            if ".." in texts and len(values) >= len(patterns) - 1:
                rest = texts.index("..")
                del patterns[rest]
                del values[rest : rest + len(values) - len(patterns)]
            if len(patterns) == len(values):
                return [
                    pair
                    for parts in zip(patterns, values)
                    for pair in self.match_pattern(*parts)
                ]
        # In `X { a: b }` only `b` is a variable.
        text = re.sub(r"([{,]\s*)\w+\s*:(?!:)", r"\1", self.code[slice(*pattern)])
        names = set(re.findall(r"(?<![\w.])[a-z_]\w*", text))
        names -= {"f32", "f64", "mut", "ref", "u16", "u32", "usize"}
        return [(names, value)]

    @functools.cached_property
    def bindings(self):
        """The names that parameters and then each `let` declare, in the order of the code."""
        bindings = []
        for function in self.functions:
            body = self.opening.get(function[1] - 1)
            if body is None:
                continue  # A declaration without a body
            for match in re.compile(r"(?<!['\w.])([a-z_]\w*)\s*:(?!:)").finditer(
                self.code, function[0], body
            ):
                name = match.span(1)
                scope = (body, function[1])
                bindings.append(Binding({match.group(1)}, name, name, function, scope))
        for match in re.finditer(r"\blet\b([^=;]*)(;|=(?!=))", self.code):
            in_condition = re.search(
                r"(?:\b(?:if|while)|&&)\s*$",
                self.code[max(0, match.start() - 50) : match.start()],
            )
            function = self.function_around(match.start())
            block = self.brace_around(match.start()) or (0, len(self.code))
            start = match.end()
            end = (
                start
                if match.group(2) == ";"
                else self.value_end(start, ";{&&" if in_condition else ";")
            )
            scope_end = block[1]
            if in_condition:
                body = self.value_end(end, ";{")
                scope_end = self.closing.get(body, end)
            pattern = match.span(1)
            bindings += [
                Binding(names, pattern, value, function, (end, scope_end))
                for names, value in self.match_pattern(pattern, (start, end))
            ]
        return bindings

    def is_bound(self, name, pos):
        """Is the name at the position a variable, a parameter or an inner function?"""
        function = self.function_around(pos)
        if function is None:
            return False
        code = self.code
        word = re.compile(rf"\b{name}\b(?!\s*::)")
        # A name in front of a colon is a field in the pattern of a `for` or `match`.
        pattern_word = re.compile(rf"\b{name}\b(?!\s*:)")

        # The spans of patterns with the name, and of the code in which the name is visible.
        spans = []
        for binding in self.bindings:
            if binding.function == function and name in binding.names:
                spans += [binding.pattern, binding.scope]

        header = re.compile(r"fn\s+\w+").match(code, function[0]).end()
        if word.search(code, header, self.opening.get(function[1] - 1, header)):
            spans.append(function)

        for match in re.compile(r"\bfor\b(?!\s*<)([^;=]*?)\bin\b").finditer(
            code, *function
        ):
            if pattern_word.search(code, *match.span(1)):
                body =self.value_end(match.end(), ";{")
                spans += [match.span(1), (body, self.closing.get(body, body))]

        closure = r"(?:[(\[{,;=&:>]|\b(?:move|return))\s*\|([^|;]*)\|"
        for match in re.compile(closure).finditer(code, *function):
            if word.search(code, *match.span(1)):
                spans.append((match.start(1), self.value_end(match.end(), ",;")))

        for start, _ in self.functions:
            if re.compile(rf"fn\s+{name}\b").match(code, start):
                block = self.brace_around(start)
                if block and self.function_around(block[0]):
                    spans.append(block)

        if any(start <= pos < end for start, end in spans):
            return True

        # The arms of all `match` blocks around the position:
        block = self.brace_around(pos)
        while block and block[0] > function[0]:
            start = block[0] + 1
            while (end := max(self.item_end(start), start + 1)) <= pos:
                start = end
            arrow = code.find("=>", start, end)
            if arrow >= 0 and self.brace_around(arrow) == block:
                guard = re.compile(r"\bif\b").search(code, start, arrow)
                if pattern_word.search(code, start, guard.start() if guard else arrow):
                    return True
            block = self.brace_around(block[0])
        return False


def lint_gated_test_helpers(filepath, rust, features):
    """
    Finds test helpers whose cargo features differ from those of the code that uses them.

    A call that is compiled without the helper does not build,
    and a helper that is compiled without its uses is dead code.
    Only functions directly in a file or module are checked, and only uses in the same file.
    """
    code = rust.code
    functions = {}
    for match in re.finditer(r"\bfn\s+(\w+)", code):
        module = rust.modules_around(match.start())[0]
        if rust.brace_around(match.start()) == module:
            functions.setdefault((module, match.group(1)), []).append(match.start())

    helpers = {}
    for (module, name), starts in functions.items():
        # Several functions with one name are alternatives for different features.
        if len(starts) == 1 and cfg_implies(
            rust.conditions_at(starts[0]), ("test",), features
        ):
            helpers.setdefault(name, {})[module] = starts[0]

    imports = [match.span() for match in re.finditer(r"\buse\b[^;]*;", code)]
    unclear_spans = [
        (match.end(), rust.closing.get(match.end(), len(code)))
        for match in CONDITIONAL_MACRO.finditer(code)
    ]
    module_files = [match.start() for match in re.finditer(r"\bmod\s+\w+\s*;", code)]

    errors = []
    for name, by_module in helpers.items():
        uses = {start: [] for start in by_module.values()}
        is_unclear = False
        has_unknown_use = False
        for match in re.finditer(rf"\b{name}\b", code):
            pos = match.start()
            before = code[max(0, pos - 200) : pos].rstrip()
            if re.search(r"\bfn$|(?<!\.)\.$", before):
                continue  # A definition, a method or a field

            path = rust.path_before(pos)
            in_import = next((s for s in imports if s[0] <= pos < s[1]), None)
            if in_import:
                brace = rust.brace_around(pos)
                while brace and brace[0] > in_import[0]:
                    path = rust.path_before(brace[0]) + path
                    brace = rust.brace_around(brace[0])
            if any(part not in ("self", "super") for part in path):
                if in_import:
                    is_unclear = True
                    break
                has_unknown_use = True
                continue

            modules = rust.modules_around(pos)[path.count("super") :]
            start = next((by_module[m] for m in modules if m in by_module), None)
            if start is None:
                continue

            function = rust.function_around(pos)
            if function and function[0] == start:
                continue  # The helper calls itself

            if any(s[0] < pos < s[1] for s in unclear_spans):
                is_unclear = True
                break

            if not path and not in_import and rust.is_bound(name, pos):
                continue  # A variable, a parameter or an inner function

            is_call = re.compile(r"\s*(?:::\s*<|\()").match(code, match.end())
            is_value = re.search(
                r"[(\[,=]\s*(?:\w+\s*::\s*)*$", before
            ) and re.compile(r"\s*[)\],;]").match(code, match.end())
            uses[start].append((pos, bool(is_call or in_import or is_value)))

        if is_unclear:
            continue

        for start, positions in uses.items():
            helper_conditions = rust.conditions_at(start)
            for pos, needs_helper in positions:
                known = rust.conditions_at(pos)
                missing = [
                    cfg_text(part)
                    for part in helper_conditions
                    if has_feature(part) and cfg_implies(known, part, features) is False
                ]
                if needs_helper and missing:
                    errors.append(
                        f"{filepath}:{rust.line_nr(pos)}: the test helper `{name}` only exists with `{', '.join(sorted(missing))}`: "
                        "use it under the same `#[cfg(…)]`, or remove the condition from the helper"
                    )

            # A public helper can have uses in other files.
            is_public = re.search(
                r"\bpub\s*(?:\([^)]*\))?\s*(?:(?:async|const|extern|unsafe)\s+)*$",
                code[max(0, start - 200) : start],
            )
            # A module in another file can use the private helpers of the modules around it.
            module = rust.modules_around(start)[0] or (0, len(code))
            has_module_file = any(module[0] <= pos < module[1] for pos in module_files)
            allows_dead_code = any(s[0] <= start < s[1] for s in rust.dead_code_spans)
            # The test harness also uses the functions that are tests themselves.
            is_test = any(s[0] <= start < s[1] for s in rust.test_spans)
            if (
                not positions
                or has_unknown_use
                or is_public
                or has_module_file
                or allows_dead_code
                or is_test
            ):
                continue
            used_under = [rust.conditions_at(pos) for pos, _ in positions]
            missing = [
                cfg_text(part)
                for part in set().union(*used_under)
                if has_feature(part)
                and all(cfg_implies(known, part, features) for known in used_under)
                and cfg_implies(helper_conditions, part, features) is False
            ]
            if missing:
                errors.append(
                    f"{filepath}:{rust.line_nr(start)}: the test helper `{name}` is only used with `{', '.join(sorted(missing))}`: "
                    "put it under the same `#[cfg(…)]`, or it is dead code without the feature"
                )
    return errors


class ImageSizes:
    """The expressions of a Rust file that decide the size of an image."""

    def __init__(self, rust):
        self.rust = rust
        self.code = rust.code

        # Whether the expression in a span has a limit, for the spans that were already checked.
        self.limited = {}

        # Resolve writes to their declarations so an inner shadow cannot change the outer value.
        # Each write has its block, the end of its statement, its operator and its expression.
        self.assignments = {}
        for match in re.finditer(
            r"(?:^|[;{}])\s*([a-z_]\w*|\([^=;{}]*\)|\[[^=;{}]*\])\s*(<<|>>|[-+*/%&|^]|)=(?!=|>)",
            self.code,
        ):
            pos = match.start(1)
            block = rust.brace_around(pos) or (0, len(self.code))
            end = rust.value_end(match.end(), ";")
            for names, value in rust.match_pattern(match.span(1), (match.end(), end)):
                for name in names:
                    declaration = self.declaration(name, pos)
                    if declaration is not None:
                        self.assignments.setdefault((name, declaration), []).append(
                            (block, end, match.group(2), value)
                        )

        # Check the values in their order, so a long chain of variables needs no deep recursion.
        values = [binding.value for binding in rust.bindings]
        values += [write[3] for writes in self.assignments.values() for write in writes]
        for value in sorted(values, key=lambda span: span[1]):
            self.is_limited(*value)

        self.spans = []
        pending = []
        for match in re.finditer(
            r"\b(?:RenderContext|Pixmap)\s*::\s*\w+\s*(?=\()", self.code
        ):
            start = match.end()
            pending.append((start, rust.closing.get(start, len(self.code))))
        while pending:
            span = pending.pop()
            if span in self.spans:
                continue
            self.spans.append(span)
            for match in re.finditer(r"\b[a-z_]\w*", self.code[slice(*span)]):
                pos = span[0] + match.start()
                name = match.group()
                is_member = re.compile(r"(?<!\.)\.\s*$").search(self.code, span[0], pos)
                declaration = (
                    None if is_member or rust.path_before(pos) else self.declaration(name, pos)
                )
                if declaration is not None:
                    pending += self.values(name, declaration, pos)
                elif re.compile(r"\s*\(").match(self.code, pos + len(name)):
                    definition = re.compile(rf"fn\s+{name}\b")
                    functions = [
                        function
                        for function in rust.functions
                        if definition.match(self.code, function[0])
                    ]
                    # With several functions of one name it is not clear which one is called.
                    if len(functions) == 1:
                        pending += self.results(functions[0])

    def results(self, function):
        """The spans of the expressions that a function returns."""
        spans = [
            (match.end(), self.rust.value_end(match.end(), ";"))
            for match in re.compile(r"\breturn\b").finditer(self.code, *function)
            if self.rust.function_around(match.start()) == function
        ]
        end = function[1] - 1
        if self.code[end] == "}":
            spans += self.block_value(self.rust.opening.get(end, end), end)
        return spans

    def block_value(self, opening, closing):
        """The span of the expression at the end of a block, or nothing if the block has no value."""
        start = opening + 1
        end = start + len(self.code[start:closing].rstrip())
        while start < end:
            next_start = self.rust.item_end(start)
            if next_start < end and self.code[next_start - 1] not in "};":
                next_start = self.rust.value_end(start, ";") + 1
                if next_start > end:
                    return [(start, end)]
            if next_start >= end:
                return [(start, end)] if self.code[end - 1] != ";" else []
            start = next_start
        return []

    def branches(self, start, end):
        """
        The values of the block, `if` with `else`, or `match` at the start of an expression.

        Returns their spans and the end of the last block, which is `start` if there is none.
        Branches that leave the expression, e.g. with `return`, have no value.
        """
        spans = []
        pos = start
        while True:
            head = re.compile(r"\s*(?:(if|match)\b|(?:unsafe\s*)?(?=\{))").match(
                self.code, pos, end
            )
            if head is None:
                return [], start
            keyword = head.group(1)
            opening = self.rust.value_end(head.end(), ";{") if keyword else head.end()
            closing = self.rust.closing.get(opening, end)
            if closing >= end:
                return [], start
            if keyword == "match":
                pos = opening + 1
                while self.code[pos:closing].strip(" \n\t\r,"):
                    pos = re.compile(r"[\s,]*").match(self.code, pos).end()
                    arm_end = max(self.rust.item_end(pos), pos + 1)
                    arrow = self.code.find("=>", pos, arm_end)
                    if arrow < 0:
                        return [], start
                    pos = arm_end
                    spans.append((arrow + 2, arm_end - (self.code[arm_end - 1] == ",")))
            else:
                spans += self.block_value(opening, closing)
            if keyword != "if":
                break
            other = re.compile(r"\s*else\b").match(self.code, closing + 1, end)
            if other is None:
                return [], start
            pos = other.end()
        leaves = re.compile(
            r"\s*(?:(?:break|continue|return)\b|(?:panic|todo|unimplemented|unreachable)\s*!)"
        )
        spans = [span for span in spans if not leaves.match(self.code, *span)]
        return spans, closing + 1

    def declaration(self, name, pos):
        """The innermost visible declaration of a name."""
        function = self.rust.function_around(pos)
        for index in range(len(self.rust.bindings) - 1, -1, -1):
            binding = self.rust.bindings[index]
            if (
                binding.function == function
                and name in binding.names
                and binding.scope[0] <= pos < binding.scope[1]
            ):
                return index
        return None

    def values(self, name, declaration, pos, for_limit=False):
        """
        The initializer and writes that can supply the value at this position.

        A write like `a *= b` keeps the values in front of it, because it also uses them.
        With `for_limit`, `a %= b` and `a &= b` replace them: only `b` limits the result.
        Writes behind the position are left out, also where a loop runs them before its next round.
        """
        initializer = self.rust.bindings[declaration].value
        spans = [initializer] if initializer[0] < initializer[1] else []
        for block, end, operator, span in self.assignments.get((name, declaration), ()):
            if end > pos:
                break
            replaces = not operator or (for_limit and operator in "%&")
            if replaces and block[0] <= pos < block[1]:
                spans.clear()
            spans.append(span)
        return spans

    def value_looks_like_size(self, start, end):
        """Follow aliases and arithmetic operands to see whether the value comes from a size."""
        pending = [(start, end)]
        seen = set()
        while pending:
            start, end = pending.pop()
            if (start, end) in seen:
                continue
            seen.add((start, end))
            if FLOAT_MATH.search(self.code, start, end):
                return True

            expression = self.code[start:end].strip()
            pos = re.compile(r"\s*").match(self.code, start, end).end()
            close = self.rust.closing.get(pos)
            if expression.startswith("(") and close == pos + len(expression) - 1:
                pending.append((pos + 1, close))
            elif re.fullmatch(r"[a-z_]\w*", expression):
                declaration = self.declaration(expression, pos)
                if declaration is not None:
                    pending += self.values(expression, declaration, pos)
            else:
                pending += [*self.branches(pos, end)[0], *self.operands(start, end)]
        return False

    def is_checked(self, expression, pos):
        """Does the function compare the expression with an upper limit in front of the position?"""
        function = self.rust.function_around(pos) or (0, 0)
        code = self.code[function[0] : pos]
        value = rf"(?<![\w.]){re.escape(expression)}"
        lower_limit = r"[01](?:\.0*)?(?![\w.])"
        return (
            re.search(rf"\.\s*contains\s*\(\s*&\s*{value}\s*\)", code)
            or re.search(rf"{value}\s*[<>]=?\s*(?!\s|[<>=]|{lower_limit})", code)
            or any(
                not re.fullmatch(lower_limit, match.group(1))
                for match in re.finditer(rf"([\w.]+)\s*[<>]=?\s*{value}(?![\w.])", code)
            )
        )

    def operands(self, start, end):
        """Split an expression at arithmetic operators outside brackets and conditions."""
        operand_start = start
        pos = self.branches(start, end)[1]
        while match := re.compile(r"[(\[{]|[-+*/%]").search(self.code, pos, end):
            if match.group() in "([{":
                pos = self.rust.closing.get(match.start(), end) + 1
            else:
                yield operand_start, match.start()
                operand_start = match.end()
                pos = self.branches(operand_start, end)[1]
        yield operand_start, end

    def is_limited(self, start, end):
        """Does the value of the expression have an upper limit?"""
        if (start, end) not in self.limited:
            # Each operand needs a limit, e.g. both in `a.min(8.0) + b`, but not `a` in `a % 8`.
            self.limited[start, end] = all(
                self.code[operand[1] : min(operand[1] + 1, end)] == "%"
                or self.is_operand_limited(*operand)
                for operand in self.operands(start, end)
            )
        return self.limited[start, end]

    def is_operand_limited(self, start, end):
        text = re.sub(r"(?:\s*\bas\s+\w+|\s*\?)*\s*$", "", self.code[start:end])
        start += len(text) - len(text.lstrip())
        text = text.lstrip()
        if re.fullmatch(r"|\d[\w.]*|(?:\w+\s*::\s*)*[A-Z][A-Z0-9_]*", text):
            return True  # Nothing in front of a minus, a number or a constant

        end = start + len(text)
        branches, pos = self.branches(start, end)
        if pos == end:
            return all(self.is_limited(*branch) for branch in branches)
        parts = self.rust.tuple_parts(start, end)
        if parts is not None:
            return all(self.is_limited(*part) for part in parts) or bool(
                self.is_checked(text, start)
            )
        # The block or variable whose method is called first, e.g. `width` in `width.ceil()`.
        variable = re.compile(r"\w+(?=\s*\.\s*\w+\s*\()").match(self.code, start, end)
        receiver_end = variable.end() if variable else pos

        calls = []
        while match := re.compile(r"(\w*)\s*([(\[{])").search(self.code, pos, end):
            bracket = match.start(2)
            pos = self.rust.closing.get(bracket, end) + 1
            if match.group(2) == "(":
                argument_end = pos - 1
                if match.group(1):
                    comma = re.compile(r",\s*$").search(
                        self.code, bracket + 1, argument_end
                    )
                    if comma:
                        argument_end = comma.start()
                calls.append((match.group(1), bracket + 1, argument_end))
        for name, *argument in reversed(calls):
            if name in LIMIT_CALLS:
                return True
            if name == "max" and not self.is_limited(*argument):
                break  # An unbounded operand removes any previous limit.
        else:
            if calls:
                name, *inner = calls[0]
                # Grouped expressions and size functions can inherit an inner limit.
                if (
                    (name == "" or name in SIZE_CALLS)
                    and inner[0] < inner[1]
                    and self.is_limited(*inner)
                ):
                    return True
                # Rounding keeps the limit of the receiver, and so does `max` with a limit.
                if (
                    receiver_end > start
                    and {call[0] for call in calls} <= ROUND_CALLS | {"max"}
                    and self.is_limited(start, receiver_end)
                ):
                    return True
        if re.fullmatch(r"\w+", text):
            declaration = self.declaration(text, start)
            if declaration is not None:
                values = self.values(text, declaration, start, for_limit=True)
                if values and all(self.is_limited(*value) for value in values):
                    return True
        return bool(self.is_checked(text, start))


def lint_image_sizes(filepath, rust):
    """
    Finds image sizes that are cast to `u16` without an upper limit.

    The cast turns every size above 65535 into 65535, and the image then needs gigabytes of memory.
    The size is followed from the call that makes a `RenderContext` or `Pixmap`
    through the variables and functions of the same file.

    Code is read from top to bottom. A size that only loses its limit in an earlier round of a loop,
    by an assignment behind the cast, is not reported.
    """
    code = rust.code
    sizes = ImageSizes(rust)
    errors = []
    for cast in re.finditer(r"\bas\s+u16\b", code):
        if not any(start <= cast.start() < end for start, end in sizes.spans):
            continue

        # Walk back over the expression, e.g. `(2.0 * size).ceil()`:
        pos = cast.start()
        while earlier_cast := re.compile(r"\bas\s+\w+\s*$").search(
            code, max(0, pos - 100), pos
        ):
            pos = earlier_cast.start()
        calls = set()
        is_group = False
        while True:
            while pos > 0 and code[pos - 1].isspace():
                pos -= 1
            if pos > 0 and code[pos - 1] == "?":
                pos -= 1
                continue
            bracket = None
            while pos > 0 and code[pos - 1] in ")]" and pos - 1 in rust.opening:
                pos = rust.opening[pos - 1]
                bracket = code[pos]
            word = re.compile(r"\w+$").search(code, max(0, pos - 100), pos)
            if word is None:
                is_group = bracket == "(" and not calls
                break
            if bracket == "(":
                calls.add(word.group())
            pos = word.start()
            separator = re.compile(r"(?:\.|::)\s*$").search(
                code, max(0, pos - 200), pos
            )
            if separator is None:
                break
            pos = separator.start()

        expression = code[pos : cast.start()]
        is_size = calls & SIZE_CALLS
        if is_group or re.fullmatch(r"\s*\w+\s*", expression):
            is_size = sizes.value_looks_like_size(pos, cast.start())
        if is_size and not sizes.is_limited(pos, cast.start()):
            errors.append(
                f"{filepath}:{rust.line_nr(cast.start())}: give this size an upper limit before `as u16`, e.g. with `.clamp(1.0, MAX_SIZE)`"
            )
    return errors


def lint_text(filepath, text, features):
    """The lints that need more than one line."""
    checks_helpers = "feature" in text and ("test" in text or is_test_path(filepath))
    checks_sizes = re.search(r"\b(?:RenderContext|Pixmap)\b", text) and "u16" in text
    if not checks_helpers and not checks_sizes:
        return []

    rust = RustFile(filepath, text)
    errors = []
    if checks_helpers:
        errors += lint_gated_test_helpers(filepath, rust, features)
    if checks_sizes:
        errors += lint_image_sizes(filepath, rust)
    return errors


def lint_file_path(filepath, args) -> int:
    with open(filepath) as f:
        lines_in = f.readlines()

    errors, lines_out = lint_lines(filepath, lines_in)
    errors += lint_text(filepath, "".join(lines_in), enabled_features(filepath))

    for error in errors:
        print(error)

    if args.fix and lines_in != lines_out:
        with open(filepath, "w") as f:
            f.writelines(lines_out)
        print(f"{filepath} fixed.")

    return len(errors)


def lint_lines(filepath, lines_in):
    last_line_was_empty = True

    errors = []
    lines_out = []
    prev_line = ""

    for line_nr, line in enumerate(lines_in):
        line_nr = line_nr + 1

        # TODO(emilk): only # and /// on lines before a keyword

        pattern = (
            r"^\s*((///)|((pub(\(\w*\))? )?((impl|fn|struct|enum|union|trait)\b))).*$"
        )
        if re.match(pattern, line):
            stripped = prev_line.strip()
            last_line_was_empty = (
                stripped == ""
                or stripped.startswith("#")
                or stripped.startswith("//")
                or stripped.endswith("{")
                or stripped.endswith("(")
                or stripped.endswith("\\")
                or stripped.endswith('r"')
                or stripped.endswith("]")
            )
            if not last_line_was_empty:
                errors.append(
                    f"{filepath}:{line_nr}: for readability, add newline before `{line.strip()}`"
                )
                lines_out.append("\n")

        if re.search(r"\(mut self.*-> Self", line) and "pub(crate)" not in line:
            if prev_line.strip() != "#[inline]":
                errors.append(
                    f"{filepath}:{line_nr}: builder methods should be marked #[inline]"
                )
                lines_out.append("#[inline]")

        if re.search(r"TODO[^(]", line):
            errors.append(f"{filepath}:{line_nr}: write 'TODO(username):' instead")

        if re.search(r"\.zip\(", line):
            errors.append(
                f"{filepath}:{line_nr}: use `std::iter::zip` or `itertools::izip!` instead of `.zip(`"
            )

        if re.search(r"\.chain\(", line):
            errors.append(
                f"{filepath}:{line_nr}: use `std::iter::chain` or `itertools::chain!` instead of `.chain(`"
            )

        if (
            "(target_os" in line
            and filepath.startswith("./crates/egui/")
            and filepath != "./crates/egui/src/os.rs"
        ):
            errors.append(
                f"{filepath}:{line_nr}: Don't use `target_os` - use ctx.os() instead."
            )

        lines_out.append(line)

        prev_line = line

    return errors, lines_out


def test_lint():
    should_pass = [
        "hello world",
        """
        /// docstring
        foo

        /// docstring
        bar
        """,
        """
        #[inline]
        pub fn with_color(mut self, color: Color32) -> Self {
            self.color = color;
            self
        }
        """,
        "for (a, b) in std::iter::zip(xs, ys) {}",
        "for (a, b, c) in itertools::izip!(xs, ys, zs) {}",
        "for x in std::iter::chain(xs, ys) {}",
        "for x in itertools::chain!(xs, ys, zs) {}",
    ]

    should_fail = [
        """
        /// docstring
        foo
        /// docstring
        bar
        """,
        """
        // not inlined
        pub fn with_color(mut self, color: Color32) -> Self {
            self.color = color;
            self
        }
        """,
        "for (a, b) in xs.iter().zip(ys) {}",
        "for x in xs.iter().chain(ys) {}",
    ]

    for code in should_pass:
        errors, _ = lint_lines("test.py", code.split("\n"))
        assert len(errors) == 0, f"expected this to pass:\n{code}\ngot: {errors}"

    for code in should_fail:
        errors, _ = lint_lines("test.py", code.split("\n"))
        assert len(errors) > 0, f"expected this to fail:\n{code}"

    test_gated_test_helpers()
    test_image_sizes()
    test_image_size_method_calls()
    test_image_size_arithmetic_assignments()
    test_image_size_tuples()
    test_image_size_repeated_names()
    test_image_size_branches()
    test_image_size_receivers()
    test_image_size_parameters()
    test_image_size_array_assignments()


def assert_lines(code, expected, features=None, filepath="src/lib.rs"):
    """Checks that the lints report exactly the lines in `expected`. The first line is 1."""
    errors = lint_text(filepath, code.strip("\n"), features or {})
    lines = [int(error.split(":")[1]) for error in errors]
    assert lines == expected, f"expected errors in {expected}:\n{code}\ngot: {errors}"


def test_gated_test_helpers():
    def module(helper, caller, body="helper();"):
        # The helper is on line 4 and its use on line 8.
        return f"""
#[cfg(test)]
mod tests {{
    {helper}
    fn helper() {{}}

    {caller}
    fn caller() {{
        {body}
    }}
}}
"""

    a = '#[cfg(feature = "a")]'
    b = '#[cfg(feature = "b")]'
    a_or_b = '#[cfg(any(feature = "a", feature = "b"))]'

    # The helper has a condition that its caller does not have:
    assert_lines(module(a, "#[test]"), [8])
    assert_lines(module(a, b), [8, 4])
    assert_lines(module(a_or_b, "#[test]"), [8])
    assert_lines(module(a, a_or_b), [8])
    assert_lines(module('#[cfg(not(feature = "a"))]', "#[test]"), [8])
    assert_lines(module(a, "#[test]", "Other::helper(); helper();"), [8])
    assert_lines(module(a, "#[test]", "self::helper();"), [8])
    assert_lines(module(a, "#[test]", "let helper = || (); self::helper();"), [8])
    assert_lines(module(a, "#[test]", "x.map(helper);"), [8])
    assert_lines(module(a, "#[test]", "x.map(self::helper);"), [8])
    assert_lines(
        module(a, "#[test]", "let callback = self::helper; let helper = || ();"), [8]
    )
    assert_lines(module(a, "#[test]", "let f = helper;"), [8])
    assert_lines(module(a, "#[test]", "if let Some(helper) = x { y(helper) }"), [])
    assert_lines(module(a, "#[test]", "x.map(|(y, helper)| z(helper));"), [])
    assert_lines(module(a, "#[test]", "match x { Some(helper) => y(helper) }"), [])
    assert_lines(module(a, "#[test]", "for (x, helper) in y { z(helper) }"), [])
    assert_lines(module(a, "#[test]", "let helper = helper();"), [8])
    assert_lines(module(a, "// " + a), [8])

    # The helper exists wherever it is used:
    assert_lines(module(a, a), [])
    assert_lines(module(a, '#[cfg(all(unix, feature = "a"))]'), [])
    assert_lines(module(a_or_b, a), [4])
    assert_lines(module(a, "#[test]", a + " helper();"), [])
    assert_lines(module(a, "#[test]", a + " let x = if y { 1 } else { helper() };"), [])
    assert_lines(module(a, "#[test]", a + " { helper(); }"), [])
    assert_lines(module(a, "#[test]", a + " { x(); } helper();"), [8])
    assert_lines(module(a, "#[test]", '#![cfg(feature = "a")] helper();'), [])
    assert_lines('#![cfg(feature = "a")]' + module(a, "#[test]"), [])

    a_b_or_c = '#[cfg(any(feature = "a", feature = "b", feature = "c"))]'
    assert_lines(module(a_b_or_c, a_or_b), [4])
    assert_lines(module(a, "#[test]", a + " if x {} else { helper(); }"), [])
    assert_lines(
        module(a, "#[test]", f"match x {{ {a} 1 => {{}} _ => helper(), }}"), [8]
    )
    assert_lines(module(a, "#[test]", '#![cfg(feature = "a")] other(); helper();'), [])
    assert_lines(
        module(a, "#[test]", 'cfg_select! { feature = "a" => { helper(); } _ => {} }'),
        [],
    )

    # A condition covers the whole statement, also with a block in front of its body:
    for start in [
        "if { ready() }",
        "if unsafe { ready() }",
        "if let X { y } = z",
        "if z && let X { y } | Y { y } = z",
        "match unsafe { z }",
        "for X { y } in z",
        "'label: while x",
    ]:
        assert_lines(module(a, "#[test]", a + start + " { helper(); }"), [])
        assert_lines(module(a, "#[test]", a + start + " { x(); } helper();"), [8])

    # Conditions are compared by their meaning:
    not_a = '#[cfg(not(feature = "a"))]'
    not_b = '#[cfg(not(feature = "b"))]'
    neither = '#[cfg(not(any(feature = "a", feature = "b")))]'
    assert_lines(module(not_a, neither), [4])
    assert_lines(module(not_a, not_b), [4], {"a": ["b"]})
    assert_lines(module(not_a, not_b), [8], {"b": ["a"]})
    assert_lines(module(a, "#[cfg(feature)]"), [8, 4])
    assert_lines(module(a, "#[cfg(not)]"), [8])

    # Conditions in `cfg_attr`:
    a_in_tests = (
        '#[cfg_attr(test, allow(x::y), doc = f!("x", 1), cfg(feature = "a"))]'
    )
    a_on_unix = '#[cfg_attr(unix, cfg(feature = "a"))]'
    assert_lines(module(a, a_in_tests), [])
    assert_lines(module(a_in_tests, "#[test]"), [8])
    assert_lines(module(a_on_unix, "#[test]"), [8])
    assert_lines(module(a_on_unix, a), [4])
    assert_lines(module(a, '#[cfg_attr(feature = "a", ignore)]'), [8])

    # A call under too many different conditions is not decided, the unused helper is:
    many = "".join(
        f'#[cfg(any(feature = "x{i}", feature = "y{i}"))]' for i in range(40)
    )
    assert_lines(module(a, many), [4])

    # Not uses of the helper:
    assert_lines(module(a, "#[test]", "x.helper();"), [])
    assert_lines(module(a, "#[test]", "use other::{helper}; helper();"), [])
    assert_lines(module(a, "#[test]", '"helper()"; /* /* */ helper() */'), [])
    assert_lines(module(a, "#[test]", "x.helper(); Other::helper();"), [])
    assert_lines(module(a, "#[test]", "let helper = || 1; helper();"), [])
    assert_lines(module(a, "#[test]", "fn helper() {} helper();"), [])

    # A variable, parameter or inner function hides the helper only where it is visible:
    for hidden in [
        "if x { let helper = || (); helper(); }",
        "if let Some(helper) = x { helper(); }",
        "while let (y, helper) = x && helper() { helper(); }",
        "for helper in x { helper(); }",
        "for X { y, helper, .. } in x { helper(); }",
        "x.map(|helper| helper());",
        "x.map(move |y, helper: F| { helper(); y(helper) });",
        "match x { Some(helper) if helper() => helper(), _ => {} }",
        "match x { None => {} X { y, helper, .. } => { helper(); } }",
        "if x { helper(); fn helper() {} }",
        "let X { y, helper, .. } = x; helper();",
    ]:
        assert_lines(module(a, "#[test]", hidden), [])
        if not hidden.endswith("; helper();"):
            assert_lines(module(a, "#[test]", hidden + "\nhelper();"), [9])
            assert_lines(module(a, "#[test]", hidden + "\nx.map(helper);"), [9])
    arms = "match x { Some(helper) => 1,\n_ => helper(), }"
    assert_lines(module(a, "#[test]", arms), [9])
    in_header = module(a, "#[test]").replace("caller()", "caller(helper: F)")
    assert_lines(in_header, [])
    method = module(a, "#[test]") + "impl X { fn helper() {} }"
    assert_lines(method, [8])

    # Conditions that are only true in tests have the same effect as `test`:
    for condition in ["any(test)", "not(not(test))", "any(all(test, unix), test)"]:
        only_tests = f"#[cfg({condition})]"
        assert_lines(module(a, "#[test]").replace("#[cfg(test)]", only_tests), [8])
    for condition in ["any(test, unix)", "not(test)"]:
        also_others = f"#[cfg({condition})]"
        assert_lines(module(a, "#[test]").replace("#[cfg(test)]", also_others), [])

    # A variable with the name of the helper is not a use of the helper:
    for body, expected in [
        ("let helper = || (); helper();", [4]),
        ("x.map(|helper| helper);", [4]),
        ("fn helper() {} helper();", [4]),
        ("let helper = helper();", []),
        ("let X { helper: y } = x; helper();", []),
        ("for X { helper: y } in x { helper(); }", []),
        ("match x { X { helper: y } => helper() }", []),
        ("y(X { helper });", []),
    ]:
        other = f"#[test] fn other() {{ {body} }} {a}"
        assert_lines(module("", other), expected)

    # The test harness uses a test that other tests call:
    for attribute in [
        "#[test]",
        "#[tokio::test(flavor = x)]",
        "#[bench]",
        "#[cfg_attr(unix, tokio::test)]",
    ]:
        assert_lines(module(attribute, a), [])
        assert_lines(module(a + attribute, "#[test]"), [8])
    assert_lines(module("#[cfg_attr(test, inline)]", a), [4])

    # Features that enable other features:
    assert_lines(module(a, b), [4], {"b": ["c"], "c": ["a"]})
    assert_lines(module(a, b), [8], {"a": ["b"], "b": []})

    # The helper does not have the condition of its uses:
    assert_lines(module("", a), [4])
    assert_lines(module("", "#[test]"), [])
    assert_lines(module("", "#[test]", a + " helper(); helper();"), [])
    assert_lines(module("", "#[test]", f"{a} helper(); {b} helper();"), [])
    assert_lines(module("", a, "x.map(helper);"), [4])
    assert_lines(module("", a, "nothing();"), [])
    calls_itself = module("", a).replace("helper() {}", "helper() { helper(); }")
    assert_lines(calls_itself, [4])
    assert_lines(module("#[allow(dead_code)]", a), [])
    assert_lines(module("#[expect(unused)]", a), [])
    assert_lines("#![allow(dead_code)]" + module("", a), [])
    assert_lines(module("", "#[allow(dead_code)] fn other() {} " + a), [4])
    assert_lines(module("", a, "helper(); Other::helper();"), [])

    # A module in another file can use the helper:
    assert_lines(module("mod child;", a), [])
    assert_lines(module("", a) + "mod other;", [4])
    assert_lines(module("pub(crate)", a).replace("pub(crate)\n", "pub(crate) "), [])
    assert_lines(module("", "#[cfg(windows)]"), [])

    # A helper outside of the module of its only caller:
    helper_in_file = """
#[cfg(all(test, windows))]
fn helper() {}

#[cfg(all(test, feature = "a"))]
mod tests {
    use super::{helper, other};
    fn caller() { helper(); }
}
"""
    assert_lines(helper_in_file, [2])
    swapped = helper_in_file.replace("windows", "FEATURE")
    swapped = swapped.replace('feature = "a"', "windows")
    swapped = swapped.replace("FEATURE", 'feature = "a"')
    assert_lines(swapped, [6, 7])

    # Alternatives for different features, and code that is not for tests:
    alternatives = module(a, "#[test]").replace(
        "fn helper() {}", 'fn helper() {} #[cfg(not(feature = "a"))] fn helper() {}'
    )
    assert_lines(alternatives, [])
    assert_lines(module(a, "#[test]").replace("#[cfg(test)]", ""), [])
    assert_lines(
        module(a, "#[test]").replace("#[cfg(test)]", "//"), [8], filepath="tests/it.rs"
    )
    shared = f"{a}\nfn helper() {{}}\npub fn run() {{ helper(); }}"
    for filepath in ["tests/common/mod.rs", "src\\tests\\a.rs", "src/tests.rs"]:
        assert_lines(shared, [3], filepath=filepath)
    assert_lines(shared, [], filepath="src/run.rs")

    # Text that is not complete Rust code:
    for code in ["#[cfg(", "#[cfg(all(test, feature = ))] fn a() {", "/* test feature"]:
        assert_lines(code + ' mod x { fn f() { f("', [])

    manifest = """
[package]
name = "x"
[features]
default = ["b"] # "not-this"
## All of it
b = [
  "c-d", # the first ]
  "dep:e",
  "f/g",
  "h?/i",
]
'j' = ['b']
k = ["m/n"]
[dependencies]
c = ["h"]
f = { version = "1", optional = true }
m = { version = "1" }
"""
    expected = {"default": ["b"], "b": ["c-d", "f"], "j": ["b"], "k": []}
    assert parse_features(manifest) == expected
    assert parse_features("[package]") == {}
    table_features = parse_features(
        """
[features]
b = ["a/extra"]
[dependencies.a]
version = "1"
optional = true
"""
    )
    assert_lines(module(a, b), [4], table_features)


def test_image_sizes():
    def lines(size, expected):
        assert_lines(
            f"let width = {size};\nlet image = Pixmap::new(width, 1);",
            expected,
        )

    lines("bounds.width() as u16", [1])
    lines("bounds.height() as u32 as u16", [1])
    lines("image.width()? as u16", [1])
    lines("(2.0 * size).ceil() as u16", [1])
    lines("(2.0 * size) as u16", [1])
    lines("(2.0 * size)\n    .ceil()\n    .max(1.0) as u16", [3])
    lines("f32::ceil(size) as u16", [1])

    lines("bounds.width().min(64.0) as u16", [])
    lines("(2.0 * size)\n    .ceil()\n    .clamp(1.0, 64.0) as u16", [])
    lines("(size.at_most(64.0) * 2.0) as u16", [])
    lines("width as u16", [])
    lines("(a + b) as u16", [])
    lines("sizes[x.round() as usize] as u16", [])
    lines('"x.width() as u16"', [])

    # The limit has to apply to the whole size:
    lines("(bounds.width() + padding.min(16.0)).ceil() as u16", [1])
    lines("(bounds.width().min(64.0) + padding.min(16.0)).ceil() as u16", [])
    lines("f32::ceil(size.min(64.0) * MAX_SCALE) as u16", [])
    lines("bounds.width().min(64.0).ceil() as u16", [])
    lines("bounds.width().min(64.0).max(1.0) as u16", [])
    lines("bounds.width().min(64.0).max(other) as u16", [1])
    lines("(bounds.width().min(64.0)).max(other).ceil() as u16", [1])
    lines("bounds.width().min(64.0).max(1.0,) as u16", [])

    # Only numbers that reach the size of an image are checked:
    angle = "let angle = angle.round() as u16;"
    assert_lines(angle, [])
    assert_lines(angle + '\n#[cfg(feature = "a")]\n#[test]\nfn a() {}', [])
    assert_lines(angle + "\nlet image = Pixmap::new(8, 8);", [])
    assert_lines("Pixmap::new(8, size.ceil() as u16);", [1])

    in_variable = "let width = size.ceil();\nPixmap::new(width as u16, 1);"
    assert_lines(in_variable, [2])
    assert_lines(in_variable.replace("size.ceil()", "size.min(64.0).ceil()"), [])
    renamed = in_variable.replace(";\n", ";\nlet raw = width; let width = raw;\n")
    assert_lines(renamed, [3])
    inner_block = "let width = size.ceil() as u16;\n{ let width = 8; }\nPixmap::new(width, 1);"
    assert_lines(inner_block, [1])
    other_function = "fn a() { let width = angle.round() as u16; }\nfn b(width: u16) { Pixmap::new(width, 1); }"
    assert_lines(other_function, [])
    in_body = "if let Some(width) = size {\nlet angle = angle.round() as u16;\nPixmap::new(width, 1);\n}"
    assert_lines(in_body, [])
    assert_lines(in_body.replace("size {", "size.ceil() as u16 {"), [1])
    assert_lines(
        """
fn render() {
    let width = bounds.width().ceil() as u16;
    if let Some(width) = preset { log(width); }
    Pixmap::new(width, 8);
}
""",
        [2],
    )

    # Sizes in variables and in the result of another function:
    def function(check, result):
        return f"""
fn size(bounds: Rect) -> Option<(u16, u16)> {{
    let (width, height) = (bounds.width(), bounds.height());
    {check}
    {result}
}}

fn render(bounds: Rect) {{
    let (width, height) = size(bounds)?;
    let image = Pixmap::new(width, height);
}}
"""

    casts = "Some((width as u16, height as u16))"
    in_range = "(allowed.contains(&width) && allowed.contains(&height))"
    assert_lines(function("", casts), [4, 4])
    assert_lines(function("", f"{in_range}.then_some((width as u16, height as u16))"), [])
    assert_lines(function("if width > MAX { return None; }", casts), [4])
    assert_lines(function("if MAX < width || height >= 64.0 { return None; }", casts), [])
    assert_lines(function("if width < 1.0 || 0.0 >= height { return None; }", casts), [4, 4])
    assert_lines(function("let width = width.min(MAX);", casts), [4])
    assert_lines(function(angle, "Some((8, 8))"), [])
    assert_lines(
        function("if debug { log(angle.round() as u16); }", "Some((8, 8))"), []
    )
    assert_lines(function("", f"if ready {{ {casts} }} else {{ None }}"), [4, 4])
    assert_lines(
        function(
            "let width; width = bounds.width().ceil() as u16;", "Some((width, 8))"
        ),
        [3],
    )
    assert_lines(function(f"if x {{ return {casts}; }}", "None"), [3, 3])
    checked = "if bounds.width() > MAX { return None; }"
    assert_lines(function(checked, "Some((bounds.width() as u16, 1))"), [])


def test_image_size_method_calls():
    code = """
struct Size { bounds: Rect, dimension: u16 }
impl Size {
    fn dimension(&self) -> u16 { self.bounds.width().ceil() as u16 }
}
fn render(s: Size) {
    let dimension = || s.bounds.height().ceil() as u16;
    Pixmap::new(s.dimension(), 8);
}
"""
    assert_lines(code, [3])
    assert_lines(code.replace("s.dimension()", "s.dimension"), [])
    assert_lines(code.replace("s.dimension()", "dimension()"), [6])
    other_type = "impl Other { fn dimension(&self) -> u16 { 8 } }"
    assert_lines(code + other_type, [])


def test_image_size_arithmetic_assignments():
    code = """
fn render(bounds: Rect, scale: f32) {
    let mut width = bounds.width();
    width = width * scale;
    Pixmap::new(width as u16, 8);
}
"""
    assert_lines(code, [4])
    assert_lines(code.replace("width = width * scale;", "width = (scale * (width));"), [4])
    assert_lines(code.replace("width = width * scale;", "width = 8.0;"), [])
    bounded = code.replace("bounds.width()", "bounds.width().min(16.0)")
    assert_lines(bounded.replace("width * scale", "width * 2.0"), [])
    in_cast = code.replace("width = width * scale;\n    ", "")
    assert_lines(in_cast.replace("width as u16", "(width * scale) as u16"), [3])
    assert_lines(in_cast.replace("width as u16", "(width % 256.0) as u16"), [])
    assert_lines(in_cast.replace("width as u16", "(width % scale) as u16"), [3])

    # A compound assignment uses the previous value and its right side:
    def compound(statement, size="bounds.width().min(16.0)", expected=()):
        changed = code.replace("width = width * scale;", statement)
        assert_lines(changed.replace("bounds.width()", size), list(expected))

    for operator in ["+", "-", "*", "/", "<<", ">>", "|", "^"]:
        compound(f"width {operator}= scale;", expected=[4])
        compound(f"width {operator}= 2;")
        compound(f"width {operator}= 2;", "bounds.width()", [4])
    compound("if x { width *= scale; }", expected=[4])
    compound("width *= scale; width = 8.0;")
    compound("width *= scale; width = width.min(8.0);")
    for operator in ["%", "&"]:
        compound(f"width {operator}= 256;", "bounds.width()")
        compound(f"width {operator}= scale;", "bounds.width()", [4])
        compound(f"if x {{ width {operator}= 256; }}", "bounds.width()", [4])


def test_image_size_tuples():
    def check(declaration, expected):
        code = f"{declaration}\nPixmap::new(\nwidth as u16,\nheight as u16);"
        assert_lines(code, expected)

    limited = "bounds.width().min(64.0)"
    size = "bounds.height()"
    check(f"let (width, height) = ({limited}, {size});", [4])
    check(f"let (width, height): (f32, f32) = ({size}, {limited},);", [3])
    check(f"let (mut width, height) = ({limited}, {limited});", [])
    check(f"let [width, height] = [{limited}, {size}];", [4])
    check(f"let (x, (width, height)) = (1, ({limited}, {size}));", [4])
    check(f"let (width, .., height) = ({limited}, {size}, {size}, {limited});", [])
    check(f"let (.., width, height) = ({size}, {size}, {limited});", [3])
    check(f"let (width, height, ..) = ({limited}, {size});", [4])
    check(f"let (width, height) = ({limited}, f(1, {size}));", [4])

    # The parts of other expressions are not known:
    check(f"let (width, height) = if x {{ ({size}, {size}) }} else {{ y }};", [3, 4])

    # Assignments to several variables use the values in front of the statement:
    start = f"let (mut width, mut height) = ({limited}, {size});"
    check(f"{start} (width, height) = (height, width);", [3])
    check(f"{start} (self.width, height) = ({size}, 8.0);", [])


def test_image_size_repeated_names():
    # Each name occurs twice, so the number of paths to the first one doubles with every line.
    code = "let a0 = bounds.width().min(0.01);\n"
    code += "".join(f"let a{i + 1} = a{i} + a{i};\n" for i in range(60))
    assert_lines(code + "Pixmap::new(a60 as u16, 1);", [])
    unlimited = code.replace(".min(0.01)", "")
    assert_lines(unlimited + "Pixmap::new(a60 as u16, 1);", [62])

    # A long chain of variables:
    code = "let a0 = bounds.width().min(8.0);\n"
    code += "".join(f"let a{i + 1} = a{i};\n" for i in range(400))
    assert_lines(code + "Pixmap::new(a400 as u16, 1);", [])


def test_image_size_branches():
    def check(size, expected):
        code = f"let raw = bounds.width();\nlet width = {size};\nPixmap::new(width as u16, 1);"
        assert_lines(code, [3] if expected else [])

    limited = "x.ceil().min(8.0)"
    size = "x.ceil()"
    check(f"{{ {limited} }}", False)
    check(f"{{ {size} }}", True)
    check(f"unsafe {{ {limited} }}", False)
    check("{ let y = x.ceil(); y.min(8.0) }", False)
    check("{ let y = x.min(8.0); y * raw }", True)

    # Each branch needs a limit, and the condition does not supply one:
    check(f"if y {{ {limited} }} else {{ {limited} }}", False)
    check(f"if y {{ {limited} }} else {{ {size} }}", True)
    check(f"if y {{ {size} }} else {{ {limited} }}", True)
    check("if y { raw } else { 8.0 }", True)
    check(f"if y {{ {limited} }} else if z {{ {size} }} else {{ 8.0 }}", True)
    check(f"if y {{ {limited} }} else if z {{ {limited} }} else {{ 8.0 }}", False)
    check(f"if a * b > c {{ {limited} }} else {{ 8.0 }}", False)
    check(f"if a.min(b) > c {{ {size} }} else {{ 8.0 }}", True)
    check(f"2.0 * if a * b > c {{ {limited} }} else {{ 8.0 }}", False)
    check(f"if y {{ {limited} }} else {{ 8.0 }} * raw", True)
    check(f"(if y {{ {limited} }} else {{ 8.0 }}).ceil()", False)
    check(f"if y {{ {limited} }} else {{ 8.0 }}.ceil()", False)
    check(f"if y {{ {size} }} else {{ 8.0 }}.ceil()", True)
    for leaves in ["return;", "return raw", "continue", 'panic!("x")']:
        check(f"if y {{ {limited} }} else {{ {leaves} }}", False)
        check(f"if y {{ {size} }} else {{ {leaves} }}", True)

    check(f"match y {{ X {{ z }} if z => {limited}, _ => {{ {limited} }} }}", False)
    check(f"match y {{ X => {{ {limited} }}, Y => 8.0, _ => return, }}", False)
    check(f"match y {{ X => {{ {limited} }} _ => {size} }}", True)
    check(f"match y {{ X => {size}, _ => {limited} }}", True)

    both = "let (width, height) = if x { (A, B) } else { (8.0, 8.0) };\nPixmap::new(width as u16, height as u16);"
    assert_lines(both.replace("A", limited).replace("B", limited), [])
    assert_lines(both.replace("A", limited).replace("B", size), [2, 2])


def test_image_size_receivers():
    def check(size, expected, start="let width = x.min(9.0);"):
        assert_lines(f"fn a() {{\n{start}\nPixmap::new({size} as u16, 1);\n}}", expected)

    for call in ["ceil", "floor", "round", "round_ties_even", "trunc"]:
        check(f"width.{call}()", [])
        check(f"width.{call}()", [3], "let width = x;")
    check("width.ceil().max(1.0)", [])
    check("width.max(1.0).ceil()", [])
    check("width.max(other).ceil()", [3])
    check("width.ceil()", [], "if width > MAX { return; }")
    check("width.scaled(y).ceil()", [3])
    check("width.size.ceil()", [3])


def test_image_size_parameters():
    def check(statement, expected):
        code = f"fn a<'b: 'c, F: Fn(f32)>(mut width: f32, y: f32) {{\n{statement}\nPixmap::new(width as u16, 1);\n}}"
        assert_lines(code, expected)

    check("width = width.ceil();", [3])
    check("width = width.ceil().min(8.0);", [])
    check("width *= 2.0;", [3])
    check("width *= y;", [])  # Nothing shows that the parameter is a calculated size.
    check("width = y.ceil(); if y { width = 8.0; }", [3])
    check("if y > z { width = 8.0; }", [3])
    check("let width = y.ceil(); let width = width.min(8.0);", [])
    assert_lines("trait A { fn a(width: f32); }\nPixmap::new(width as u16, 1);", [])
    assert_lines(
        "fn a(mut width: u16) {\nwidth = x.ceil() as u16;\nPixmap::new(width, 1);\n}", [2]
    )


def test_image_size_array_assignments():
    def check(assignment, expected):
        code = f"let [mut width, mut height] = [x.min(8.0), y.min(8.0)];\n{assignment};\nPixmap::new(\nwidth as u16,\nheight as u16);"
        assert_lines(code, expected)

    check("[width, height] = [x.ceil(), y.ceil()]", [4, 5])
    check("[width, height] = [8.0, y.ceil()]", [5])
    check("[height, width] = [height, width]", [])
    check("sizes[0] = x.ceil()", [])


def main():
    test_lint()  # Make sure we are bug free before we run!

    parser = argparse.ArgumentParser(description="Lint Rust code with custom linter.")
    parser.add_argument(
        "files",
        metavar="file",
        type=str,
        nargs="*",
        help="File paths. Empty = all files, recursively.",
    )
    parser.add_argument(
        "--fix", dest="fix", action="store_true", help="Automatically fix the files"
    )

    args = parser.parse_args()

    num_errors = 0

    if args.files:
        for filepath in args.files:
            num_errors += lint_file_path(filepath, args)
    else:
        script_dirpath = os.path.dirname(os.path.realpath(__file__))
        root_dirpath = os.path.abspath(f"{script_dirpath}/..")
        os.chdir(root_dirpath)

        exclude = {
            "target",
            "target_ra",  # legacy Rust Analyzer target dir
            "target_wasm",
        }
        for root, dirs, files in os.walk(".", topdown=True):
            dirs[:] = [d for d in dirs if d not in exclude]
            for filename in files:
                if filename.endswith(".rs"):
                    filepath = os.path.join(root, filename)
                    num_errors += lint_file_path(filepath, args)

    if num_errors == 0:
        print(f"{sys.argv[0]} finished without error")
        sys.exit(0)
    else:
        print(f"{sys.argv[0]} found {num_errors} errors.")
        sys.exit(1)


if __name__ == "__main__":
    main()
