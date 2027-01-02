#!/usr/bin/env python3
"""
Runs custom linting on Rust code and on the GitHub workflows.
"""

import argparse
import os
import re
import sys


WORKFLOW_DIR = os.path.join(".github", "workflows")

# The start of the events of a workflow, with the value on the same line.
WORKFLOW_ON = re.compile(r"""^(?:on|"on"|'on')\s*:(.*)""")

# A quoted text, a comment, a bracket of a YAML flow list or map, or the event.
FLOW_TOKEN = re.compile(
    r"""(?<![^\s\[{,])(?:"(?:\\.|[^"\\])*"|'(?:''|[^'])*')"""
    r"""|(?<!\S)#.*|[\[{\]}]|(?<![\w-])pull_request_target(?![\w-])"""
)


def is_workflow(filepath) -> bool:
    return filepath.endswith((".yml", ".yaml")) and os.path.dirname(
        os.path.abspath(filepath)
    ).endswith(os.sep + WORKFLOW_DIR)


def lint_workflow_lines(filepath, lines_in):
    """
    Reports `pull_request_target` where it is an event of `on:`.

    The same word in the settings of another event, such as a branch name, is fine.
    """
    errors = []
    in_events = False
    is_flow = None  # Are the events in brackets? `None` before the first one.
    indent = 0  # Of the first event, when there are no brackets.
    depth = 0  # Of the open brackets.

    for line_nr, line in enumerate(lines_in, start=1):
        text = line.rstrip()
        if not text:
            continue

        start = WORKFLOW_ON.match(text) if depth == 0 else None
        if start:
            in_events, is_flow, depth = True, None, 0
            text = start.group(1)
        elif depth == 0 and re.match(r"[^\s#\-\[{]", text):
            in_events = False  # The next key of the workflow.
        if not in_events or not text.strip():
            continue

        content = text.lstrip()
        if is_flow is None:
            if content.startswith("#"):
                continue
            is_flow = content[0] in "[{"
            indent = len(text) - len(content)

        is_event = False
        if is_flow:
            for token in FLOW_TOKEN.findall(text):
                if token in ("[", "{"):
                    depth += 1
                elif token in ("]", "}"):
                    depth -= 1
                elif depth == 1 and token.strip("\"'") == "pull_request_target":
                    is_event = True
        elif len(text) - len(content) == indent:
            is_event = re.match(
                r"""(?:-\s+)?["']?pull_request_target["']?\s*(?::|\s#|$)""", content
            )

        if is_event:
            errors.append(
                f"{filepath}:{line_nr}: GitHub blocks `pull_request_target` in public repositories by default. Use `pull_request` or `schedule` instead"
            )
    return errors


def lint_file_path(filepath, args) -> int:
    with open(filepath) as f:
        lines_in = f.readlines()

    if is_workflow(filepath):
        errors, lines_out = lint_workflow_lines(filepath, lines_in), lines_in
    else:
        errors, lines_out = lint_lines(filepath, lines_in)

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

    pass


def test_lint_workflow():
    should_pass = [
        "on:\n  pull_request:\n    types: [closed]",
        "on: [push, pull_request]",
        "# `pull_request_target` is blocked\non: push  # not pull_request_target",
        "on: push\njobs:\n  a:\n    if: github.event_name != 'pull_request_target'",
        "on: {push: {branches: [pull_request_target]}}",
        "on:\n  push:\n    branches:\n      - pull_request_target",
        "on: [push]\nenv:\n  pull_request_target: 1",
    ]

    # Each with the line of the event.
    should_fail = [
        ("on:\n  pull_request_target:\n    types: [closed]", 2),
        ("on:\n  push:\n  pull_request_target: # closed", 3),
        ("on:\n  - push\n  - pull_request_target", 3),
        ("on: pull_request_target", 1),
        ("on: [push, pull_request_target]", 1),
        ("on: [\n  push,\n  pull_request_target,\n]", 3),
        ("on: [push,\n  workflow_dispatch, pull_request_target]", 2),
        ("on: {push: {branches: ['a]']}, pull_request_target: {}}", 1),
        ("on: {push: {branches: [feature/o'neil]}, 'pull_request_target': {}}", 1),
        (r'''on: {push: {branches: ["a\"[b"]}, 'pull_request_target': {}}''', 1),
        ("on: {push: {branches: ['a'' # [b']}, 'pull_request_target': {}}", 1),
        ("on:\n- push\n- pull_request_target # closed\njobs:", 3),
        ("on:\n  push:\n    branches: [main]\n\n  pull_request_target:", 5),
        ("'on': {push: {}, \"pull_request_target\": {types: [closed]}}", 1),
    ]

    for code in should_pass:
        errors = lint_workflow_lines("test.yml", code.split("\n"))
        assert errors == [], f"expected this to pass:\n{code}\ngot: {errors}"

    for code, line_nr in should_fail:
        errors = lint_workflow_lines("test.yml", code.split("\n"))
        assert len(errors) == 1 and errors[0].startswith(f"test.yml:{line_nr}: "), (
            f"expected this to fail on line {line_nr}:\n{code}\ngot: {errors}"
        )

    assert is_workflow("./.github/workflows/rust.yml")
    assert is_workflow(".github/workflows/rust.yaml")
    assert not is_workflow("./.github/workflows/actions.lock")
    assert not is_workflow("./.github/dependabot.yml")


def main():
    # Make sure we are bug free before we run!
    test_lint()
    test_lint_workflow()

    parser = argparse.ArgumentParser(
        description="Lint Rust code and GitHub workflows with custom linter."
    )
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
                filepath = os.path.join(root, filename)
                if filename.endswith(".rs") or is_workflow(filepath):
                    num_errors += lint_file_path(filepath, args)

    if num_errors == 0:
        print(f"{sys.argv[0]} finished without error")
        sys.exit(0)
    else:
        print(f"{sys.argv[0]} found {num_errors} errors.")
        sys.exit(1)


if __name__ == "__main__":
    main()
