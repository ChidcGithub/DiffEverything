#!/usr/bin/env python3
"""Generate the repository social preview from a recent commit diff.

Design: black background, centered white "DiffEverything" (Barlow Bold) plus a
smaller right-aligned "in your terminal" in code font. The background contains
multiple non-repeating snippets (2-8 lines each, mixing red deletions and green
additions) from mixed hunks of a randomly selected recent commit. Snippets are
slanted 21 degrees and placed by a scored offset search that favors a small
overlap with existing snippets (but not excessive overlap), covers empty banner
space, and blurs farther from the center. Organic blue-noise anchors avoid a
grid/zone feel; each anchor offset is refined by scoring every glyph/character
pixel by proximity: too close (overlap) and too far both lower the score, and
nearby overlapping placements favor contrasting line counts. If the selected
commit has only additions or only deletions, no new image is written.

The GitHub Actions `social-preview` workflow runs this on pushes to main and on
a schedule so the artwork refreshes automatically from recent project history.
"""

from __future__ import annotations

import argparse
import math
import random
import re
import subprocess
import sys
from pathlib import Path

try:
    from PIL import Image, ImageChops, ImageDraw, ImageFilter, ImageFont
except ImportError as error:  # pragma: no cover - helpful local error
    raise SystemExit(
        "Pillow is required: python -m pip install pillow"
    ) from error

ROOT = Path(__file__).resolve().parent.parent
WIDTH, HEIGHT = 1280, 640
SLANT_DEGREES = 21.0
TITLE_LINE_1 = "DiffEverything"
TITLE_LINE_2 = "in your terminal"
MAX_PAIRS = 16
MAX_LINE_CHARS = 38
SECOND_LINE_FONT_SIZE = 50
DIFF_FONT_SIZE = 29
DIFF_LINE_HEIGHT = 44

ANSI_RE = re.compile(r"\x1b\[[0-9;]*[A-Za-z]")

Pair = list[tuple[str, str]]
Snippet = list[tuple[str, str]]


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
) -> tuple[str, list[Pair] | None]:
    candidates = recent_commits()
    if not candidates:
        raise SystemExit("no recent git commits found")
    rng = random.Random(seed) if seed is not None else random.SystemRandom()
    if requested:
        commit = requested
        pairs = diff_pairs_for_commit(commit)
        if not pairs:
            # A commit with only additions or only deletions (or no mixed hunk)
            # must leave the existing image untouched.
            return commit[:10], None
        if len(pairs) > MAX_PAIRS:
            indexes = sorted(rng.sample(range(len(pairs)), MAX_PAIRS))
            pairs = [pairs[index] for index in indexes]
        return commit[:10], pairs

    rng.shuffle(candidates)
    fallback: tuple[str, list[Pair]] | None = None
    for commit in candidates:
        pairs = diff_pairs_for_commit(commit)
        if not pairs:
            continue
        if fallback is None or len(pairs) > len(fallback[1]):
            fallback = (commit, pairs)
        if len(pairs) >= MAX_PAIRS:
            if len(pairs) > MAX_PAIRS:
                indexes = sorted(rng.sample(range(len(pairs)), MAX_PAIRS))
                pairs = [pairs[index] for index in indexes]
            return commit[:10], pairs
    if fallback is not None:
        return fallback[0][:10], fallback[1]
    return candidates[0][:10], None


def group_snippets(pairs: list[Pair], rng: random.Random) -> list[Snippet]:
    """Group pairs into snippets of 2-8 lines, each with both colors."""
    target_count = min(8, len(pairs))
    sizes = [1] * target_count
    remaining = len(pairs) - target_count
    while remaining > 0:
        expandable = [index for index, size in enumerate(sizes) if size < 4]
        if not expandable:
            break
        chosen = rng.choice(expandable)
        sizes[chosen] += 1
        remaining -= 1
    snippets: list[Snippet] = []
    index = 0
    for pair_count in sizes:
        snippet: Snippet = []
        for pair in pairs[index : index + pair_count]:
            snippet.extend(pair)
        index += pair_count
        if 2 <= len(snippet) <= 8:
            snippets.append(snippet)
    rng.shuffle(snippets)
    return snippets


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


def render_diff_block(snippet: Snippet, mono: ImageFont.FreeTypeFont) -> Image.Image:
    probe = ImageDraw.Draw(Image.new("RGBA", (1, 1), (0, 0, 0, 0)))
    texts = [f"{sign} {line}" for sign, line in snippet]
    widths = [probe.textbbox((0, 0), text, font=mono)[2] for text in texts]
    width = max(widths) + 18
    height = len(snippet) * DIFF_LINE_HEIGHT + 12
    patch = Image.new("RGBA", (width, height), (0, 0, 0, 0))
    draw = ImageDraw.Draw(patch)
    for index, ((sign, _), text) in enumerate(zip(snippet, texts)):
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


def coverage_mask(block: Image.Image) -> Image.Image:
    """Quarter-resolution binary coverage mask for fast overlap scoring."""
    small_w = max(1, round(block.width / 4))
    small_h = max(1, round(block.height / 4))
    alpha = block.getchannel("A").resize((small_w, small_h), Image.Resampling.BOX)
    # Preserve thin antialiased text strokes when downsampling the coverage mask.
    return alpha.point(lambda value: 255 if value > 1 else 0)


def crop_at(mask: Image.Image, qx: int, qy: int) -> tuple[Image.Image, int, int] | None:
    grid_w, grid_h = WIDTH // 4, HEIGHT // 4
    sx = max(0, qx)
    sy = max(0, qy)
    ex = min(grid_w, qx + mask.width)
    ey = min(grid_h, qy + mask.height)
    if ex <= sx or ey <= sy:
        return None
    crop = mask.crop((sx - qx, sy - qy, ex - qx, ey - qy))
    return crop, sx, sy


def blue_noise_centers(count: int, rng: random.Random) -> list[tuple[float, float]]:
    """Randomly distribute center anchors evenly without a visible grid."""
    points: list[tuple[float, float]] = []
    if count <= 0:
        return points
    points.append((rng.uniform(WIDTH * 0.08, WIDTH * 0.92), rng.uniform(HEIGHT * 0.10, HEIGHT * 0.90)))
    for _ in range(1, count):
        best_point: tuple[float, float] | None = None
        best_distance = -1.0
        for _ in range(600):
            px = rng.uniform(-WIDTH * 0.05, WIDTH * 1.05)
            py = rng.uniform(HEIGHT * 0.02, HEIGHT * 0.98)
            nearest = min(
                ((px - qx) ** 2 + (py - qy) ** 2) ** 0.5 for qx, qy in points
            )
            if nearest > best_distance:
                best_distance = nearest
                best_point = (px, py)
        assert best_point is not None
        points.append(best_point)
    return points


def compute_placements(
    blocks: list[Image.Image],
    line_counts: list[int],
    rng: random.Random,
) -> list[tuple[int, int]]:
    """Anchor snippets organically and refine each offset by character score."""
    grid_w, grid_h = WIDTH // 4, HEIGHT // 4
    cell_total = grid_w * grid_h
    occupancy = Image.new("L", (grid_w, grid_h), 0)
    line_grid = Image.new("L", (grid_w, grid_h), 0)
    title_mask = Image.new("L", (grid_w, grid_h), 0)
    title_draw = ImageDraw.Draw(title_mask)
    title_draw.ellipse(
        [
            (WIDTH / 2 - 430) / 4,
            (HEIGHT / 2 - 132) / 4,
            (WIDTH / 2 + 430) / 4,
            (HEIGHT / 2 + 132) / 4,
        ],
        fill=255,
    )

    sigma = 14.0
    ideal_density = 42.0
    width = 50.0
    density_lut = [
        math.exp(-(((value - ideal_density) / width) ** 2))
        for value in range(256)
    ]

    count = len(blocks)
    anchors = blue_noise_centers(count, rng)
    rotation = rng.uniform(0, math.tau)
    anchors.sort(
        key=lambda point: (
            math.atan2(point[1] - HEIGHT / 2, point[0] - WIDTH / 2) - rotation
        )
        % math.tau
    )
    # Assign large/small snippets alternately around the anchor sequence so
    # nearby placements contrast in line count.
    sorted_blocks = sorted(range(count), key=lambda index: line_counts[index])
    arranged: list[int] = []
    low, high = 0, count - 1
    while low <= high:
        arranged.append(sorted_blocks[high])
        high -= 1
        if low <= high:
            arranged.append(sorted_blocks[low])
            low += 1
    assignments = list(zip(arranged, anchors))

    results: list[tuple[int, int] | None] = [None] * count
    density = occupancy.filter(ImageFilter.GaussianBlur(sigma))

    for block_index, (anchor_x, anchor_y) in assignments:
        block = blocks[block_index]
        new_lines = max(2, min(8, line_counts[block_index]))
        mask = coverage_mask(block)
        candidates: list[tuple[int, int]] = []
        for dy in (-75, -38, 0, 38, 75):
            for dx in (-110, -55, 0, 55, 110):
                candidates.append(
                    (
                        int(anchor_x + dx + rng.uniform(-12, 12)),
                        int(anchor_y + dy + rng.uniform(-10, 10)),
                    )
                )
        for _ in range(70):
            candidates.append(
                (
                    int(anchor_x + rng.uniform(-135, 135)),
                    int(anchor_y + rng.uniform(-95, 95)),
                )
            )
        rng.shuffle(candidates)

        best: tuple[float, int, int, Image.Image, int, int] | None = None
        for xc, yc in candidates:
            qx = round((xc - block.width / 2) / 4)
            qy = round((yc - block.height / 2) / 4)
            clipped = crop_at(mask, qx, qy)
            if clipped is None:
                continue
            crop, sx, sy = clipped
            inside = crop.histogram()[255]
            if inside == 0:
                continue
            existing = occupancy.crop((sx, sy, sx + crop.width, sy + crop.height))
            in_title = title_mask.crop((sx, sy, sx + crop.width, sy + crop.height))
            density_crop = density.crop((sx, sy, sx + crop.width, sy + crop.height))
            line_crop = line_grid.crop((sx, sy, sx + crop.width, sy + crop.height))
            overlap = ImageChops.multiply(crop, existing).histogram()[255]
            overlap_title = ImageChops.multiply(crop, in_title).histogram()[255]

            # Score every glyph/character pixel individually by its proximity
            # to already placed diff characters.
            weighted_density = ImageChops.multiply(crop, density_crop)
            hist = weighted_density.histogram()
            summed = 0.0
            nonzero_pixels = 0
            for value in range(1, 256):
                pixel_count = hist[value]
                if pixel_count:
                    summed += pixel_count * density_lut[value]
                    nonzero_pixels += pixel_count
            zero_pixels = max(0, inside - nonzero_pixels)
            char_score = (summed + zero_pixels * density_lut[0]) / inside

            overlapping_line_pixels = ImageChops.multiply(crop, line_crop)
            line_hist = overlapping_line_pixels.histogram()
            line_overlap_total = sum(line_hist[1:9])
            contrast_bonus = 0.0
            if line_overlap_total > 0:
                weighted_gap = sum(
                    line_hist[value] * abs(value - new_lines)
                    for value in range(1, 9)
                )
                contrast_bonus = min(1.0, weighted_gap / (line_overlap_total * 5.0))

            overlap_fraction = overlap / inside
            title_fraction = overlap_title / inside
            new_coverage = (inside - overlap) / cell_total
            anchor_distance = (
                (xc - anchor_x) ** 2 + (yc - anchor_y) ** 2
            ) ** 0.5
            score = (
                char_score * 1.2
                + new_coverage * 1.4
                + contrast_bonus * 0.7
                - 1.5 * abs(overlap_fraction - 0.06)
                - 5.0 * max(0.0, overlap_fraction - 0.22)
                - 2.0 * title_fraction
                - 0.0015 * anchor_distance
                + rng.uniform(0.0, 0.01)
            )
            if best is None or score > best[0]:
                best = (score, qx, qy, crop, sx, sy)
        if best is None:
            results[block_index] = (int(anchor_x), int(anchor_y))
            continue
        _, qx, qy, crop, sx, sy = best
        region = occupancy.crop((sx, sy, sx + crop.width, sy + crop.height))
        occupancy.paste(ImageChops.lighter(region, crop), (sx, sy))
        line_grid.paste(
            Image.new("L", (crop.width, crop.height), new_lines),
            (sx, sy),
            crop,
        )
        density = occupancy.filter(ImageFilter.GaussianBlur(sigma))
        paste_x = qx * 4
        paste_y = qy * 4
        results[block_index] = (
            paste_x + block.width // 2,
            paste_y + block.height // 2,
        )

    return [item if item is not None else (WIDTH // 2, HEIGHT // 2) for item in results]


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
    for radius, low, high in [(1.5, 24, 96), (3.0, 84, 160), (4.5, 148, 255)]:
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
) -> tuple[str, list[Snippet] | None]:
    selected, pairs = choose_pairs(seed, commit)
    short = selected[:10]
    if pairs is None:
        return short, None
    rng = random.Random(seed) if seed is not None else random.SystemRandom()
    snippets = group_snippets(pairs, rng)

    mono = find_font(DIFF_FONT_SIZE, bold=True, mono=True)
    rendered_blocks = [render_diff_block(snippet, mono) for snippet in snippets]
    line_counts = [len(snippet) for snippet in snippets]
    scored_placements = compute_placements(rendered_blocks, line_counts, rng)

    background = Image.new("RGBA", (WIDTH, HEIGHT), (0, 0, 0, 0))
    for block, (xc, yc) in zip(rendered_blocks, scored_placements):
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
    return short, snippets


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
        help="Deterministic random seed for choosing a commit, snippets and offsets",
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
    short, snippets = generate(output, args.seed, args.commit)
    if snippets is None:
        print(
            f"skipped: commit {short} has only additions, only deletions, or no mixed diff hunk; existing image left unchanged"
        )
        return 0
    print(f"social preview: {output}")
    print(f"commit: {short}")
    for snippet in snippets:
        print(
            f"  snippet ({len(snippet)} lines): "
            + " | ".join(f"{sign} {line}" for sign, line in snippet)
        )
    return 0


if __name__ == "__main__":
    sys.exit(main())
