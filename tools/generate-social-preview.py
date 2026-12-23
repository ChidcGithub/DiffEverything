#!/usr/bin/env python3
"""Generate the repository social preview from a recent commit diff.

Design: black background, centered white "DiffEverything in your terminal"
title, and a 21-degree slanted diff snippet in the background built from
changed lines (additions in green, deletions in red) randomly chosen from a
recent commit.

The GitHub Actions `social-preview` workflow runs this on pushes to main and on
a schedule so the artwork refreshes automatically from recent project history.
"""

from __future__ import annotations

import argparse
import random
import re
import subprocess
import sys
from pathlib import Path

try:
    from PIL import Image, ImageDraw, ImageFilter, ImageFont
except ImportError as error:  # pragma: no cover - helpful local error
    raise SystemExit(
        "Pillow is required: python -m pip install pillow"
    ) from error

ROOT = Path(__file__).resolve().parent.parent
WIDTH, HEIGHT = 1280, 640
SLANT_DEGREES = 21.0
TITLE_LINE_1 = "DiffEverything"
TITLE_LINE_2 = "in your terminal"
MAX_DIFF_ROWS = 10
MAX_LINE_CHARS = 64

ANSI_RE = re.compile(r"\x1b\[[0-9;]*[A-Za-z]")


def run_git(*args: str) -> str:
    result = subprocess.run(
        ["git", *args],
        cwd=ROOT,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
    )
    if result.returncode != 0:
        return ""
    return result.stdout


def recent_commits(limit: int = 80) -> list[str]:
    output = run_git("log", "--no-merges", "-n", str(limit), "--format=%H")
    return [line.strip() for line in output.splitlines() if line.strip()]


def clean_line(raw: str) -> str:
    line = ANSI_RE.sub("", raw).rstrip("\r\n")
    line = " ".join(line.expandtabs(4).split())
    if len(line) > MAX_LINE_CHARS:
        line = line[: MAX_LINE_CHARS - 1] + "…"
    return line


def readable_changed_line(line: str) -> bool:
    if len(line) < 8:
        return False
    if line in {"{", "}", ");", "];", "else {", "},", "*/", "<!--"}:
        return False
    if line.startswith(("//", "#", "/*", "*", "<!--")):
        return False
    if line.count("|") >= 2 or line.startswith("|"):
        return False
    return True


def parse_diff_lines(diff: str) -> list[tuple[str, str]]:
    rows: list[tuple[str, str]] = []
    for raw in diff.splitlines():
        if raw.startswith(("+++", "---")):
            continue
        if raw.startswith(("+", "-")):
            sign = raw[0]
            line = clean_line(raw[1:])
            if readable_changed_line(line):
                rows.append((sign, line))
    return rows


def diff_rows_for_commit(commit: str) -> list[tuple[str, str]] | None:
    # Prefer Rust source changes: they give clean, readable code lines instead
    # of documentation tables or generated manifests.
    diff = run_git(
        "show",
        "--format=",
        "--no-color",
        "--unified=0",
        "--no-ext-diff",
        commit,
        "--",
        "*.rs",
    )
    rows = parse_diff_lines(diff) if diff else []
    if not any(sign == "+" for sign, _ in rows) or not any(
        sign == "-" for sign, _ in rows
    ):
        diff = run_git(
            "show",
            "--format=",
            "--no-color",
            "--unified=0",
            "--no-ext-diff",
            commit,
            "--",
        )
        rows = parse_diff_lines(diff) if diff else []
    if not any(sign == "+" for sign, _ in rows) or not any(
        sign == "-" for sign, _ in rows
    ):
        return None
    return rows


def choose_rows(rows: list[tuple[str, str]], rng: random.Random) -> list[tuple[str, str]]:
    if len(rows) <= MAX_DIFF_ROWS:
        return rows
    # Pick a contiguous window when it has both signs; otherwise take a mix
    # while preserving diff order.
    starts = list(range(0, len(rows) - MAX_DIFF_ROWS + 1))
    rng.shuffle(starts)
    for start in starts:
        window = rows[start : start + MAX_DIFF_ROWS]
        if any(sign == "+" for sign, _ in window) and any(
            sign == "-" for sign, _ in window
        ):
            return window
    selected = rows[:MAX_DIFF_ROWS]
    if not any(sign == "+" for sign, _ in selected):
        selected[-1] = next(row for row in rows if row[0] == "+")
    if not any(sign == "-" for sign, _ in selected):
        selected[-2] = next(row for row in rows if row[0] == "-")
    return selected


def choose_commit(
    seed: int | None, requested: str | None
) -> tuple[str, list[tuple[str, str]]]:
    candidates = recent_commits()
    if requested:
        candidates = [requested]
    if not candidates:
        raise SystemExit("no recent git commits found")
    rng = random.Random(seed) if seed is not None else random.SystemRandom()
    if not requested:
        rng.shuffle(candidates)
    for commit in candidates:
        rows = diff_rows_for_commit(commit)
        if rows:
            return commit, choose_rows(rows, rng)
    raise SystemExit("could not find a recent commit with added and removed lines")


def find_font(size: int, bold: bool = False, mono: bool = False) -> ImageFont.FreeTypeFont:
    if mono:
        names = [
            r"C:\Windows\Fonts\consolab.ttf" if bold else r"C:\Windows\Fonts\consola.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSansMono-Bold.ttf"
            if bold
            else "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
            "/usr/share/fonts/truetype/liberation2/LiberationMono-Bold.ttf"
            if bold
            else "/usr/share/fonts/truetype/liberation2/LiberationMono-Regular.ttf",
            "/System/Library/Fonts/Menlo.ttc",
        ]
    else:
        names = [
            r"C:\Windows\Fonts\seguisb.ttf" if bold else r"C:\Windows\Fonts\segoeui.ttf",
            r"C:\Windows\Fonts\segoeuib.ttf" if bold else r"C:\Windows\Fonts\segoeui.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf"
            if bold
            else "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
            "/usr/share/fonts/truetype/liberation2/LiberationSans-Bold.ttf"
            if bold
            else "/usr/share/fonts/truetype/liberation2/LiberationSans-Regular.ttf",
            "/System/Library/Fonts/Helvetica.ttc",
        ]
    for name in names:
        path = Path(name)
        if path.exists():
            return ImageFont.truetype(str(path), size)
    return ImageFont.load_default()


def find_title_font(size: int) -> ImageFont.FreeTypeFont:
    # Bundled handwriting face (SIL OFL) keeps local and CI output consistent.
    bundled = ROOT / "tools" / "fonts" / "Kalam-Bold.ttf"
    if bundled.exists():
        return ImageFont.truetype(str(bundled), size)
    for fallback in (
        r"C:\Windows\Fonts\segoescb.ttf",
        r"C:\Windows\Fonts\Inkfree.ttf",
        "/usr/share/fonts/truetype/comic-neue/ComicNeue-Bold.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
    ):
        path = Path(fallback)
        if path.exists():
            return ImageFont.truetype(str(path), size)
    return ImageFont.load_default()


def fit_title_font(draw: ImageDraw.ImageDraw, max_width: int) -> ImageFont.FreeTypeFont:
    # Handwritten first line, enlarged until it fills the allowed width.
    for size in range(150, 40, -2):
        font = find_title_font(size)
        box = draw.textbbox((0, 0), TITLE_LINE_1, font=font)
        if box[2] - box[0] <= max_width:
            return font
    return find_title_font(44)


SECOND_LINE_FONT_SIZE = 50


def generate(
    output: Path,
    seed: int | None,
    commit: str | None,
) -> tuple[str, list[tuple[str, str]]]:
    selected, rows = choose_commit(seed, commit)
    short = selected[:10]

    layer = Image.new("RGBA", (WIDTH, HEIGHT), (0, 0, 0, 0))
    draw = ImageDraw.Draw(layer)
    mono = find_font(29, bold=True, mono=True)
    line_height = 44

    # Center the block of changed lines, then rotate the whole layer 21
    # degrees around the card center.
    texts = [f"{sign} {line}" for sign, line in rows]
    text_widths = [
        draw.textbbox((0, 0), text, font=mono)[2] for text in texts
    ]
    block_width = max(text_widths) if text_widths else 0
    block_height = len(texts) * line_height
    start_x = max(24, (WIDTH - block_width) // 2)
    start_y = (HEIGHT - block_height) // 2

    for index, ((sign, _), text) in enumerate(zip(rows, texts)):
        color = (63, 185, 80, 150) if sign == "+" else (248, 81, 73, 150)
        draw.text(
            (start_x, start_y + index * line_height),
            text,
            font=mono,
            fill=color,
        )

    rotated = layer.rotate(
        SLANT_DEGREES,
        resample=Image.Resampling.BICUBIC,
        center=(WIDTH / 2, HEIGHT / 2),
    )
    canvas = Image.new("RGBA", (WIDTH, HEIGHT), (0, 0, 0, 255))
    canvas.alpha_composite(rotated)

    # Darken the center band behind the title slightly so the white copy stays
    # crisp while the colored diff lines remain visible around it.
    shade = Image.new("RGBA", (WIDTH, HEIGHT), (0, 0, 0, 0))
    sd = ImageDraw.Draw(shade)
    sd.ellipse(
        [WIDTH // 2 - 640, HEIGHT // 2 - 175, WIDTH // 2 + 700, HEIGHT // 2 + 175],
        fill=(0, 0, 0, 130),
    )
    shade = shade.filter(ImageFilter.GaussianBlur(78))
    canvas.alpha_composite(shade)

    draw = ImageDraw.Draw(canvas)
    title_font = fit_title_font(draw, 800)
    second_font = find_font(SECOND_LINE_FONT_SIZE, bold=True, mono=True)
    box1 = draw.textbbox((0, 0), TITLE_LINE_1, font=title_font)
    box2 = draw.textbbox((0, 0), TITLE_LINE_2, font=second_font)
    w1, h1 = box1[2] - box1[0], box1[3] - box1[1]
    w2, h2 = box2[2] - box2[0], box2[3] - box2[1]
    gap = 14
    total_h = h1 + gap + h2
    top = (HEIGHT - total_h) // 2
    left1 = (WIDTH - w1) // 2
    x1 = left1 - box1[0]
    y1 = top - box1[1]
    # Second line stays in code font, smaller, right-aligned under the first line.
    left2 = left1 + w1 - w2
    x2 = left2 - box2[0]
    y2 = top + h1 + gap - box2[1]

    shadow = Image.new("RGBA", (WIDTH, HEIGHT), (0, 0, 0, 0))
    sdraw = ImageDraw.Draw(shadow)
    sdraw.text((x1 + 4, y1 + 5), TITLE_LINE_1, font=title_font, fill=(0, 0, 0, 210))
    sdraw.text((x2 + 4, y2 + 5), TITLE_LINE_2, font=second_font, fill=(0, 0, 0, 210))
    shadow = shadow.filter(ImageFilter.GaussianBlur(10))
    canvas.alpha_composite(shadow)
    draw.text((x1, y1), TITLE_LINE_1, font=title_font, fill=(255, 255, 255, 255))
    draw.text((x2, y2), TITLE_LINE_2, font=second_font, fill=(255, 255, 255, 255))

    output.parent.mkdir(parents=True, exist_ok=True)
    canvas.convert("RGB").save(output, optimize=True)
    return short, rows


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--output",
        default=str(ROOT / "docs" / "assets" / "social-preview.png"),
        help="Output PNG path",
    )
    parser.add_argument(
        "--seed",
        type=int,
        default=None,
        help="Deterministic random seed for choosing a commit and lines",
    )
    parser.add_argument(
        "--commit",
        default=None,
        help="Use this commit instead of choosing randomly from recent commits",
    )
    args = parser.parse_args()
    output = Path(args.output)
    if not output.is_absolute():
        output = ROOT / output
    short, rows = generate(output, args.seed, args.commit)
    print(f"social preview: {output}")
    print(f"commit: {short}")
    for sign, line in rows:
        print(f"  {sign} {line}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
