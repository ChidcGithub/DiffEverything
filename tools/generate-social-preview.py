#!/usr/bin/env python3
"""Generate the repository social preview from a recent commit diff.

Design: black background, centered white "DiffEverything" (Barlow Bold) plus a
smaller right-aligned "in your terminal" in code font. The background places
multiple non-repeating snippets at random positions, all slanted 21 degrees;
each snippet is a paired deletion (red) plus addition (green) from a mixed hunk
of a randomly selected recent commit. Snippets are laid out on a coverage grid
with a computed offset so the banner is filled edge-to-edge, and snippets
farther from the center are progressively blurred.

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
TARGET_BLOCKS = 10
MAX_LINE_CHARS = 64
SECOND_LINE_FONT_SIZE = 50
DIFF_FONT_SIZE = 29
DIFF_LINE_HEIGHT = 44

ANSI_RE = re.compile(r"\x1b\[[0-9;]*[A-Za-z]")

Pair = list[tuple[str, str]]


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


def parse_diff_pairs(diff: str) -> list[Pair]:
    """Return non-repeating (deletion, addition) pairs from mixed hunks."""
    hunks: list[tuple[list[str], list[str]]] = []
    current: tuple[list[str], list[str]] | None = None
    for raw in diff.splitlines():
        if raw.startswith("@@"):
            current = ([], [])
            hunks.append(current)
            continue
        if raw.startswith(("+++", "---")):
            continue
        if current is None:
            continue
        if raw.startswith(("+", "-")):
            sign = raw[0]
            line = clean_line(raw[1:])
            if not readable_changed_line(line):
                continue
            if sign == "+":
                current[1].append(line)
            else:
                current[0].append(line)

    pairs: list[Pair] = []
    seen: set[str] = set()
    for removed, added in hunks:
        if not removed or not added:
            continue
        # Pair changed lines in order within the same mixed hunk. Keeping one
        # red and one green line per snippet guarantees both colors appear.
        remaining_removed = list(removed)
        remaining_added = list(added)
        while remaining_removed and remaining_added:
            removed_line = None
            while remaining_removed:
                candidate = remaining_removed.pop(0)
                if candidate not in seen:
                    removed_line = candidate
                    seen.add(candidate)
                    break
            added_line = None
            while remaining_added:
                candidate = remaining_added.pop(0)
                if candidate not in seen:
                    added_line = candidate
                    seen.add(candidate)
                    break
            if removed_line is None or added_line is None:
                break
            pairs.append([("-", removed_line), ("+", added_line)])
    return pairs


def diff_pairs_for_commit(commit: str) -> list[Pair]:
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
    pairs = parse_diff_pairs(diff) if diff else []
    if not pairs:
        diff = run_git(
            "show",
            "--format=",
            "--no-color",
            "--unified=0",
            "--no-ext-diff",
            commit,
            "--",
        )
        pairs = parse_diff_pairs(diff) if diff else []
    return pairs


def choose_pairs(
    seed: int | None, requested: str | None
) -> tuple[str, list[Pair]]:
    candidates = recent_commits()
    if requested:
        candidates = [requested]
    if not candidates:
        raise SystemExit("no recent git commits found")
    rng = random.Random(seed) if seed is not None else random.SystemRandom()
    if not requested:
        rng.shuffle(candidates)
    fallback: tuple[str, list[Pair]] | None = None
    for commit in candidates:
        pairs = diff_pairs_for_commit(commit)
        if not pairs:
            continue
        if fallback is None or len(pairs) > len(fallback[1]):
            fallback = (commit, pairs)
        if len(pairs) >= TARGET_BLOCKS:
            if len(pairs) > TARGET_BLOCKS:
                chosen = rng.sample(pairs, TARGET_BLOCKS)
                # Preserve original order inside the commit for determinism.
                chosen_ids = {id(pair) for pair in chosen}
                chosen = [pair for pair in pairs if id(pair) in chosen_ids]
            else:
                chosen = pairs
            return commit, chosen
    if fallback is not None:
        commit, pairs = fallback
        return commit, pairs
    raise SystemExit(
        "could not find a recent commit with hunks containing added and removed lines"
    )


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


def render_diff_block(pair: Pair, mono: ImageFont.FreeTypeFont) -> Image.Image:
    probe = ImageDraw.Draw(Image.new("RGBA", (1, 1), (0, 0, 0, 0)))
    texts = [f"{sign} {line}" for sign, line in pair]
    widths = [probe.textbbox((0, 0), text, font=mono)[2] for text in texts]
    width = max(widths) + 18
    height = len(pair) * DIFF_LINE_HEIGHT + 12
    patch = Image.new("RGBA", (width, height), (0, 0, 0, 0))
    draw = ImageDraw.Draw(patch)
    for index, ((sign, _), text) in enumerate(zip(pair, texts)):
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


def compute_placements(
    blocks: list[Image.Image], rng: random.Random
) -> list[tuple[int, int]]:
    """Compute a randomly offset coverage grid so snippets fill the banner."""
    count = len(blocks)
    if count == 0:
        return []
    columns = 5 if count >= 9 else 4 if count >= 7 else 3 if count >= 5 else 2
    rows = max(1, (count + columns - 1) // columns)
    cell_w = WIDTH / columns
    cell_h = HEIGHT / rows
    # Spread the grid slightly beyond the edges and shift it by a random
    # coverage offset, keeping the banner filled to all four borders.
    margin_x = max(18.0, cell_w * 0.08)
    margin_y = max(14.0, cell_h * 0.07)
    offset_x = rng.uniform(-margin_x, margin_x)
    offset_y = rng.uniform(-margin_y, margin_y)
    cells = [(col, row) for row in range(rows) for col in range(columns)]
    rng.shuffle(cells)
    placements: list[tuple[int, int]] = []
    for index, block in enumerate(blocks):
        col, row = cells[index]
        jitter_x = rng.uniform(-cell_w * 0.18, cell_w * 0.18)
        jitter_y = rng.uniform(-cell_h * 0.18, cell_h * 0.18)
        xc = int((col + 0.5) * cell_w + offset_x + jitter_x)
        yc = int((row + 0.5) * cell_h + offset_y + jitter_y)
        placements.append((xc, yc))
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


def generate(
    output: Path,
    seed: int | None,
    commit: str | None,
) -> tuple[str, list[Pair]]:
    selected, pairs = choose_pairs(seed, commit)
    short = selected[:10]
    rng = random.Random(seed) if seed is not None else random.SystemRandom()

    mono = find_font(DIFF_FONT_SIZE, bold=True, mono=True)
    rendered_blocks = [render_diff_block(pair, mono) for pair in pairs]
    placements = compute_placements(rendered_blocks, rng)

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
    return short, pairs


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
        help="Deterministic random seed for choosing a commit, pairs and positions",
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
    short, pairs = generate(output, args.seed, args.commit)
    print(f"social preview: {output}")
    print(f"commit: {short}")
    for lines in pairs:
        print(f"  pair: {' | '.join(f'{sign} {line}' for sign, line in lines)}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
