#!/usr/bin/env python3
"""Generate the repository social preview from a recent commit diff.

Design: black background, centered white "DiffEverything" (Barlow Bold) plus a
smaller right-aligned "in your terminal" in code font. The background places
multiple non-repeating snippets of changed lines (green additions, red
deletions) from a randomly selected recent commit at random positions, all
slanted 21 degrees; snippets farther from the center are blurred more.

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
TARGET_BLOCKS = 5
MAX_DIFF_ROWS = 15
MAX_LINE_CHARS = 64
SECOND_LINE_FONT_SIZE = 50
DIFF_FONT_SIZE = 29
DIFF_LINE_HEIGHT = 44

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


def recent_commits(limit: int = 120) -> list[str]:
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
    # Never repeat the same changed line in the artwork.
    unique: list[tuple[str, str]] = []
    seen: set[str] = set()
    for sign, line in rows:
        if line in seen:
            continue
        seen.add(line)
        unique.append((sign, line))
    return unique


def sample_mixed_rows(
    rows: list[tuple[str, str]], rng: random.Random, limit: int
) -> list[tuple[str, str]]:
    if len(rows) <= limit:
        return rows
    plus = [index for index, (sign, _) in enumerate(rows) if sign == "+"]
    minus = [index for index, (sign, _) in enumerate(rows) if sign == "-"]
    if not plus or not minus:
        selected = rng.sample(range(len(rows)), limit)
        selected.sort()
        return [rows[index] for index in selected]
    total = len(plus) + len(minus)
    minus_count = round(limit * len(minus) / total)
    minus_count = max(1, min(len(minus), minus_count))
    plus_count = max(1, min(len(plus), limit - minus_count))
    minus_count = min(len(minus), max(1, limit - plus_count))
    # Keep at least a couple of lines of each color when available.
    if len(minus) >= 2 and minus_count < 2:
        minus_count = 2
    if len(plus) >= 2 and plus_count < 2:
        plus_count = 2
    selected = set(rng.sample(plus, plus_count)) | set(rng.sample(minus, minus_count))
    if len(selected) < limit:
        remaining = [i for i in range(len(rows)) if i not in selected]
        selected.update(rng.sample(remaining, min(limit - len(selected), len(remaining))))
    ordered = sorted(selected)[:limit]
    return [rows[index] for index in ordered]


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
    fallback: tuple[str, list[tuple[str, str]]] | None = None
    for commit in candidates:
        rows = diff_rows_for_commit(commit)
        if not rows:
            continue
        plus_count = sum(1 for sign, _ in rows if sign == "+")
        minus_count = len(rows) - plus_count
        if fallback is None or (
            min(plus_count, minus_count) > min(
                sum(1 for sign, _ in fallback[1] if sign == "+"),
                sum(1 for sign, _ in fallback[1] if sign == "-"),
            )
        ):
            fallback = (commit, rows)
        if (
            len(rows) >= MAX_DIFF_ROWS
            and plus_count >= 4
            and minus_count >= 4
        ):
            return commit, sample_mixed_rows(rows, rng, MAX_DIFF_ROWS)
    if fallback is not None:
        commit, rows = fallback
        return commit, sample_mixed_rows(rows, rng, MAX_DIFF_ROWS)
    raise SystemExit("could not find a recent commit with added and removed lines")


def partition_rows(
    rows: list[tuple[str, str]], rng: random.Random
) -> list[list[tuple[str, str]]]:
    block_count = min(TARGET_BLOCKS, max(1, (len(rows) + 1) // 2))
    blocks: list[list[tuple[str, str]]] = []
    for index in range(block_count):
        start = index * len(rows) // block_count
        end = (index + 1) * len(rows) // block_count
        if end > start:
            blocks.append(rows[start:end])
    rng.shuffle(blocks)
    return blocks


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
    # Bundled professional sans face (SIL OFL) keeps local and CI consistent.
    bundled = ROOT / "tools" / "fonts" / "Barlow-Bold.ttf"
    if bundled.exists():
        return ImageFont.truetype(str(bundled), size)
    for fallback in (
        r"C:\Windows\Fonts\seguisb.ttf",
        r"C:\Windows\Fonts\segoeuib.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
    ):
        path = Path(fallback)
        if path.exists():
            return ImageFont.truetype(str(path), size)
    return ImageFont.load_default()


def fit_title_font(draw: ImageDraw.ImageDraw, max_width: int) -> ImageFont.FreeTypeFont:
    # Professional first line, enlarged until it fills the allowed width.
    for size in range(150, 40, -2):
        font = find_title_font(size)
        box = draw.textbbox((0, 0), TITLE_LINE_1, font=font)
        if box[2] - box[0] <= max_width:
            return font
    return find_title_font(44)


def render_diff_block(
    rows: list[tuple[str, str]],
    mono: ImageFont.FreeTypeFont,
) -> Image.Image:
    probe = ImageDraw.Draw(Image.new("RGBA", (1, 1), (0, 0, 0, 0)))
    texts = [f"{sign} {line}" for sign, line in rows]
    widths = [probe.textbbox((0, 0), text, font=mono)[2] for text in texts]
    width = max(widths) + 18
    height = len(rows) * DIFF_LINE_HEIGHT + 12
    patch = Image.new("RGBA", (width, height), (0, 0, 0, 0))
    draw = ImageDraw.Draw(patch)
    for index, ((sign, _), text) in enumerate(zip(rows, texts)):
        color = (63, 185, 80, 160) if sign == "+" else (248, 81, 73, 160)
        draw.text((8, index * DIFF_LINE_HEIGHT + 4), text, font=mono, fill=color)
    rotated = patch.rotate(
        SLANT_DEGREES,
        resample=Image.Resampling.BICUBIC,
        expand=True,
        fillcolor=(0, 0, 0, 0),
    )
    bbox = rotated.getbbox()
    if bbox is not None:
        rotated = rotated.crop(bbox)
    return rotated


def choose_positions(
    blocks: list[Image.Image], rng: random.Random
) -> list[tuple[int, int]]:
    placements: list[tuple[int, int]] = []
    for _block in blocks:
        chosen: tuple[int, int] | None = None
        for attempt in range(400):
            xc = rng.randint(60, WIDTH - 60)
            yc = rng.randint(50, HEIGHT - 50)
            # Keep the title area relatively clear; later attempts relax this.
            in_title = ((xc - WIDTH / 2) / 480) ** 2 + (
                (yc - HEIGHT / 2) / 155
            ) ** 2 < 1.0
            if in_title and attempt < 300:
                continue
            if attempt < 360 and any(
                abs(xc - px) < 125 and abs(yc - py) < 95 for px, py in placements
            ):
                continue
            chosen = (xc, yc)
            break
        if chosen is None:
            chosen = (rng.randint(60, WIDTH - 60), rng.randint(50, HEIGHT - 50))
        placements.append(chosen)
    return placements


def apply_radial_blur(layer: Image.Image) -> Image.Image:
    # Build a smooth radial mask: 0 at the center (sharp) -> 255 at the edges.
    mw, mh = WIDTH // 4, HEIGHT // 4
    mask_small = Image.new("L", (mw, mh), 0)
    pixels = mask_small.load()
    cx, cy = WIDTH / 2, HEIGHT / 2
    max_distance = (cx * cx + cy * cy) ** 0.5
    for y in range(mh):
        py = (y + 0.5) * HEIGHT / mh
        for x in range(mw):
            px = (x + 0.5) * WIDTH / mw
            distance = ((px - cx) ** 2 + (py - cy) ** 2) ** 0.5
            normalized = max(0.0, min(1.0, (distance - 135.0) / (max_distance - 135.0)))
            pixels[x, y] = int(round(255 * (normalized**1.15)))
    mask = mask_small.resize((WIDTH, HEIGHT), Image.Resampling.BICUBIC)

    out = layer.copy()
    for radius, low, high in [(2.0, 24, 96), (4.0, 84, 160), (6.0, 148, 255)]:
        blurred = layer.filter(ImageFilter.GaussianBlur(radius))
        lut = [
            0
            if value <= low
            else 255
            if value >= high
            else int((value - low) * 255 / (high - low))
            for value in range(256)
        ]
        out = Image.composite(blurred, out, mask.point(lut))
    return out


def generate(
    output: Path,
    seed: int | None,
    commit: str | None,
) -> tuple[str, list[list[tuple[str, str]]]]:
    selected, rows = choose_commit(seed, commit)
    short = selected[:10]
    rng = random.Random(seed) if seed is not None else random.SystemRandom()
    blocks = partition_rows(rows, rng)

    mono = find_font(DIFF_FONT_SIZE, bold=True, mono=True)
    rendered_blocks = [render_diff_block(block, mono) for block in blocks]
    placements = choose_positions(rendered_blocks, rng)

    background = Image.new("RGBA", (WIDTH, HEIGHT), (0, 0, 0, 0))
    for block, (xc, yc) in zip(rendered_blocks, placements):
        paste_x = xc - block.width // 2
        paste_y = yc - block.height // 2
        _paste_clipped(background, block, paste_x, paste_y)
    background = apply_radial_blur(background)
    canvas = Image.new("RGBA", (WIDTH, HEIGHT), (0, 0, 0, 255))
    canvas.alpha_composite(background)

    # Darken the center band behind the title slightly so the white copy stays
    # crisp while the colored diff snippets remain visible around it.
    shade = Image.new("RGBA", (WIDTH, HEIGHT), (0, 0, 0, 0))
    sd = ImageDraw.Draw(shade)
    sd.ellipse(
        [WIDTH // 2 - 640, HEIGHT // 2 - 175, WIDTH // 2 + 700, HEIGHT // 2 + 175],
        fill=(0, 0, 0, 135),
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
    return short, blocks


def _paste_clipped(canvas: Image.Image, patch: Image.Image, x: int, y: int) -> None:
    src_x = max(0, -x)
    src_y = max(0, -y)
    dst_x = max(0, x)
    dst_y = max(0, y)
    copy_w = min(patch.width - src_x, WIDTH - dst_x)
    copy_h = min(patch.height - src_y, HEIGHT - dst_y)
    if copy_w <= 0 or copy_h <= 0:
        return
    cropped = patch.crop((src_x, src_y, src_x + copy_w, src_y + copy_h))
    canvas.alpha_composite(cropped, (dst_x, dst_y))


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
        help="Deterministic random seed for choosing a commit, lines and positions",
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
    short, blocks = generate(output, args.seed, args.commit)
    print(f"social preview: {output}")
    print(f"commit: {short}")
    for block in blocks:
        print("  block:")
        for sign, line in block:
            print(f"    {sign} {line}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
