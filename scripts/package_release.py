import argparse
import hashlib
import json
import re
import sys
import zipfile
from pathlib import Path

from package_installer import ensure_pawnio_modules


GITHUB_REPO = "CnRuQi/WatchGame"


def parse_version(cargo_toml: Path) -> str:
    content = cargo_toml.read_text(encoding="utf-8")
    current_section = ""
    fallback = ""
    for raw_line in content.splitlines():
        line = raw_line.strip()
        if line.startswith("[") and line.endswith("]"):
            current_section = line
            continue
        if current_section in ("[workspace.package]", "[package]"):
            match = re.match(r'^version\s*=\s*"([^"]+)"', line)
            if match:
                if current_section == "[workspace.package]":
                    return match.group(1)
                fallback = match.group(1)
    if fallback:
        return fallback
    raise RuntimeError(f"无法从 {cargo_toml} 解析版本号")


def calc_sha256(file_path: Path) -> str:
    h = hashlib.sha256()
    with file_path.open("rb") as f:
        for chunk in iter(lambda: f.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()


def main() -> int:
    parser = argparse.ArgumentParser(description="生成 WatchGame 便携 ZIP、SHA256SUMS.txt 与 version.json")
    parser.add_argument("--notes", default="", help="写入 version.json 的更新说明文本")
    parser.add_argument("--notes-file", default="", help="从 UTF-8 文件读取更新说明文本")
    parser.add_argument("--prerelease", action="store_true", help="强制标记为预发布版（默认按版本号是否含 '-' 自动判断）")
    parser.add_argument("--min-allowed", default="1.0.0-beta", help="写入 version.json 的 minAllowed 版本")
    args = parser.parse_args()

    root_dir = Path(__file__).resolve().parent.parent
    version = parse_version(root_dir / "Cargo.toml")
    tag_name = f"v{version}"
    dist_dir = root_dir / "dist"
    portable_dir = dist_dir / "watchgame-portable"
    exe_path = portable_dir / "WatchGame.exe"
    flag_path = portable_dir / "portable.flag"

    if not exe_path.is_file() or not flag_path.is_file():
        print(
            f"[ERROR] 未找到完整便携目录 {portable_dir}（需含 WatchGame.exe 与 portable.flag），请先运行 scripts/package_installer.py",
            file=sys.stderr,
        )
        return 1

    try:
        ensure_pawnio_modules(portable_dir / "modules")
    except Exception as exc:
        print(f"[ERROR] PawnIO.Modules 准备失败: {exc}", file=sys.stderr)
        return 1

    zip_name = f"WatchGame-{tag_name}-windows-x64.zip"
    zip_path = dist_dir / zip_name
    if zip_path.exists():
        zip_path.unlink()

    print(f">>> 正在压制便携包: {zip_path} ...")
    with zipfile.ZipFile(zip_path, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as zipf:
        for file_path in sorted(portable_dir.rglob("*")):
            if not file_path.is_file():
                continue
            arcname = file_path.relative_to(portable_dir).as_posix()
            zipf.write(file_path, arcname)

    zip_bytes = zip_path.stat().st_size
    zip_sha256 = calc_sha256(zip_path)

    setup_name = f"WatchGame-Setup-{tag_name}-windows-x64.exe"
    setup_path = dist_dir / setup_name
    setup_sha256 = ""
    setup_url = ""
    sums_lines: list[str] = []
    if setup_path.is_file():
        setup_sha256 = calc_sha256(setup_path)
        setup_url = f"https://github.com/{GITHUB_REPO}/releases/download/{tag_name}/{setup_name}"
        sums_lines.append(f"{setup_sha256}  {setup_name}")
    sums_lines.append(f"{zip_sha256}  {zip_name}")

    sums_path = dist_dir / "SHA256SUMS.txt"
    sums_path.write_text("\n".join(sums_lines) + "\n", encoding="utf-8")

    notes = args.notes
    if args.notes_file:
        notes = Path(args.notes_file).read_text(encoding="utf-8").strip()
    if not notes:
        notes = f"WatchGame {tag_name} 更新：详见 GitHub Releases 发布说明。"

    is_prerelease = args.prerelease or ("-" in version.split("+", 1)[0])
    version_data = {
        "version": version,
        "tagName": tag_name,
        "zipName": zip_name,
        "zipUrl": f"https://github.com/{GITHUB_REPO}/releases/download/{tag_name}/{zip_name}",
        "sha256": zip_sha256,
        "sizeBytes": zip_bytes,
        "setupName": setup_name if setup_sha256 else "",
        "setupUrl": setup_url,
        "setupSha256": setup_sha256,
        "notes": notes,
        "prerelease": is_prerelease,
        "minAllowed": args.min_allowed,
    }
    version_json_path = dist_dir / "version.json"
    version_json_path.write_text(
        json.dumps(version_data, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
    )

    print("==================================================")
    print(f"  便携包: {zip_path} ({zip_bytes / (1024 * 1024):.2f} MB)")
    print(f"  SHA-256: {zip_sha256}")
    if setup_sha256:
        print(f"  安装版: {setup_path} (SHA-256: {setup_sha256})")
    print(f"  校验清单: {sums_path}")
    print(f"  升级元数据: {version_json_path} (prerelease={is_prerelease})")
    print("==================================================")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
