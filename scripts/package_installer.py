import argparse
import hashlib
import io
import os
import re
import shutil
import subprocess
import sys
import tempfile
import urllib.error
import urllib.request
import zipfile
from pathlib import Path

PAWNIO_MODULES_VERSION = "0.2.11"
PAWNIO_MODULES_RELEASE_URL = (
    "https://github.com/namazso/PawnIO.Modules/releases/download/0.2.11/release_0_2_11.zip"
)
PAWNIO_MODULES_ZIP_SHA256 = "43608cb89bc84247fef1368a139013f7d043e17db6d6c8dfc9b46bf0905a81f4"
PAWNIO_MODULES_FILES: dict[str, tuple[int, str]] = {
    "IntelMSR.bin": (
        5324,
        "d6ed85d65ab17a22f813ef98207d6d537155ee2ded5976a21cb48413c9b92e5f",
    ),
    "AMDFamily17.bin": (
        10652,
        "dae74615761b78bdf064dfb3e136252ddcc6fc727d88f14738d0e5800d427a91",
    ),
    "COPYING": (
        27032,
        "1e7e6bae5a5bde32f1ae5a7c37a082d1ab03cf89354f7f936ac40be9e39a6531",
    ),
}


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
    raise RuntimeError(f"无法从 {cargo_toml} 的 [workspace.package] 或 [package] 解析版本号")


def derive_numeric_version(version: str) -> str:
    core = version.strip().lstrip("vV").split("+", 1)[0].split("-", 1)[0]
    parts = [p for p in core.split(".") if p.isdigit()]
    while len(parts) < 4:
        parts.append("0")
    return ".".join(parts[:4])


def find_iscc() -> Path | None:
    env_iscc = os.environ.get("ISCC_PATH")
    if env_iscc and Path(env_iscc).is_file():
        return Path(env_iscc)
    which_iscc = shutil.which("iscc")
    if which_iscc:
        return Path(which_iscc)
    candidates = [
        Path(os.environ.get("LOCALAPPDATA", "")) / "Programs" / "Inno Setup 6" / "ISCC.exe",
        Path(r"C:\Program Files (x86)\Inno Setup 6\ISCC.exe"),
        Path(r"C:\Program Files\Inno Setup 6\ISCC.exe"),
    ]
    for cand in candidates:
        if str(cand) and cand.is_file():
            return cand
    return None


def find_cargo() -> Path | None:
    which_cargo = shutil.which("cargo")
    if which_cargo:
        return Path(which_cargo)
    candidates = [
        Path(os.environ.get("CARGO_HOME", "")) / "bin" / "cargo.exe",
        Path.home() / ".cargo" / "bin" / "cargo.exe",
    ]
    for cand in candidates:
        if str(cand) and cand.is_file():
            return cand
    return None


def calc_sha256(file_path: Path) -> str:
    h = hashlib.sha256()
    with file_path.open("rb") as f:
        for chunk in iter(lambda: f.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()


def _verify_file(path: Path, expected_size: int, expected_sha256: str) -> bool:
    if not path.is_file():
        return False
    return path.stat().st_size == expected_size and calc_sha256(path).lower() == expected_sha256


def _extract_verified_modules_from_zip(zip_bytes: bytes, dest_dir: Path) -> None:
    zip_sha = hashlib.sha256(zip_bytes).hexdigest().lower()
    if zip_sha != PAWNIO_MODULES_ZIP_SHA256:
        raise RuntimeError(
            f"PawnIO.Modules {PAWNIO_MODULES_VERSION} 压缩包 SHA-256 校验失败: "
            f"actual={zip_sha}, expected={PAWNIO_MODULES_ZIP_SHA256}"
        )
    dest_dir.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(io.BytesIO(zip_bytes)) as zf:
        members = {Path(info.filename).name: info for info in zf.infolist() if not info.is_dir()}
        for fname, (expected_size, expected_sha) in PAWNIO_MODULES_FILES.items():
            info = members.get(fname)
            if info is None:
                raise RuntimeError(
                    f"PawnIO.Modules {PAWNIO_MODULES_VERSION} 压缩包缺少必需文件: {fname}"
                )
            raw = zf.read(info)
            actual_sha = hashlib.sha256(raw).hexdigest().lower()
            if len(raw) != expected_size or actual_sha != expected_sha:
                raise RuntimeError(
                    f"PawnIO.Modules 文件校验失败 ({fname}): "
                    f"size={len(raw)}/{expected_size}, sha256={actual_sha}/{expected_sha}"
                )
            (dest_dir / fname).write_bytes(raw)


def _write_pawnio_source_txt(modules_dir: Path) -> None:
    lines = [
        f"PawnIO.Modules {PAWNIO_MODULES_VERSION} (LGPL-2.1-or-later)",
        "=" * 56,
        "",
        "Upstream Repository : https://github.com/namazso/PawnIO.Modules",
        f"Release Tag         : {PAWNIO_MODULES_VERSION}",
        f"Source Tree         : https://github.com/namazso/PawnIO.Modules/tree/{PAWNIO_MODULES_VERSION}",
        f"Release Archive     : {PAWNIO_MODULES_RELEASE_URL}",
        f"Archive SHA-256     : {PAWNIO_MODULES_ZIP_SHA256}",
        "License             : LGPL-2.1-or-later (see COPYING in this directory)",
        "",
        "Included Files & SHA-256 Checksums:",
    ]
    for fname, (size, sha) in PAWNIO_MODULES_FILES.items():
        lines.append(f"  - {fname} ({size} bytes): {sha}")
    lines.extend(
        [
            "",
            "Compliance & Replacement Notice:",
            "  These signed bytecode modules are distributed as separate, replaceable files",
            "  under LGPL-2.1-or-later. They are NOT statically linked or embedded into",
            "  WatchGame.exe, and WatchGame does NOT bundle PawnIO.sys or PawnIO_setup.exe.",
            "  Users may independently replace files in this modules\\ directory or install",
            "  PawnIO separately from https://pawnio.eu.",
            "",
        ]
    )
    (modules_dir / "SOURCE.txt").write_text("\n".join(lines), encoding="utf-8")


def _try_copy_from_cache(cache_dir: Path, target_dir: Path) -> bool:
    if not cache_dir.is_dir():
        return False
    for fname, (expected_size, expected_sha) in PAWNIO_MODULES_FILES.items():
        if not _verify_file(cache_dir / fname, expected_size, expected_sha):
            return False
    if cache_dir.resolve() != target_dir.resolve():
        target_dir.mkdir(parents=True, exist_ok=True)
        for fname in PAWNIO_MODULES_FILES:
            shutil.copy2(cache_dir / fname, target_dir / fname)
    return True


def ensure_pawnio_modules(target_modules_dir: Path) -> None:
    """Ensure verified PawnIO.Modules 0.2.11 files + COPYING + SOURCE.txt exist in target dir."""
    if _try_copy_from_cache(target_modules_dir, target_modules_dir):
        _write_pawnio_source_txt(target_modules_dir)
        print(f"  [OK] 已校验目标目录现有 PawnIO.Modules {PAWNIO_MODULES_VERSION}: {target_modules_dir}")
        return

    cache_candidates: list[Path] = []
    local_app_data = os.environ.get("LOCALAPPDATA")
    if local_app_data:
        cache_candidates.append(Path(local_app_data) / "WatchGame" / "modules")
    temp_root = Path(os.environ.get("TEMP") or tempfile.gettempdir())
    temp_cache = temp_root / f"pawnio-modules-{PAWNIO_MODULES_VERSION}"
    cache_candidates.append(temp_cache)

    for cache_dir in cache_candidates:
        if _try_copy_from_cache(cache_dir, target_modules_dir):
            _write_pawnio_source_txt(target_modules_dir)
            print(
                f"  [OK] 已从已校验本地缓存复制 PawnIO.Modules {PAWNIO_MODULES_VERSION}: "
                f"{cache_dir} -> {target_modules_dir}"
            )
            return

    print(
        f"  [下载] 正在拉取 PawnIO.Modules {PAWNIO_MODULES_VERSION}: {PAWNIO_MODULES_RELEASE_URL}"
    )
    req = urllib.request.Request(
        PAWNIO_MODULES_RELEASE_URL,
        headers={"User-Agent": "WatchGame-Packager/1.0"},
    )
    try:
        with urllib.request.urlopen(req, timeout=30) as resp:
            zip_bytes = resp.read()
    except urllib.error.URLError as exc:
        raise RuntimeError(
            f"无法下载 PawnIO.Modules {PAWNIO_MODULES_VERSION} ({PAWNIO_MODULES_RELEASE_URL}): {exc}"
        ) from exc
    except OSError as exc:
        raise RuntimeError(
            f"下载 PawnIO.Modules {PAWNIO_MODULES_VERSION} 时发生网络/IO 错误: {exc}"
        ) from exc

    _extract_verified_modules_from_zip(zip_bytes, temp_cache)
    _write_pawnio_source_txt(temp_cache)
    target_modules_dir.mkdir(parents=True, exist_ok=True)
    for fname in PAWNIO_MODULES_FILES:
        shutil.copy2(temp_cache / fname, target_modules_dir / fname)
    _write_pawnio_source_txt(target_modules_dir)
    print(f"  [OK] 已下载并校验 PawnIO.Modules {PAWNIO_MODULES_VERSION} 至 {target_modules_dir}")


def ensure_utf8_bom(file_path: Path) -> None:
    data = file_path.read_bytes()
    if not data.startswith(b"\xef\xbb\xbf"):
        file_path.write_bytes(b"\xef\xbb\xbf" + data)
        print(f"  [编码] 已补齐 UTF-8 BOM: {file_path}")


def write_portable_readme(path: Path, version: str) -> None:
    text = f"""WatchGame v{version} 便携版使用说明
================================

1. 直接双击 WatchGame.exe 即可运行（无需安装）。
2. 本目录包含 portable.flag 标记文件，所有配置（config.toml）、历史数据库（watchgame.db）与日志都会自动保存在本目录的 data\\ 文件夹内，不污染系统目录。
3. 请将整个解压目录放到常规可写文件夹（例如 D:\\Tools\\WatchGame\\），避免直接放在 C:\\Program Files\\ 下导致便携数据无法写入。
4. 如需启用 ETW 实时 FPS / 帧时间采集，请在托盘菜单或主界面点击「以管理员身份重启」（UAC 提权）。
5. 本包 modules\\ 目录内附带 LGPL-2.1 许可的 PawnIO.Modules {PAWNIO_MODULES_VERSION} 独立签名模块（不含 PawnIO.sys 驱动本体）。如需核心级 CPU 温度/功耗读数，请前往 https://pawnio.eu 自行安装 PawnIO (>= 2.1.0) 并以管理员身份启动 WatchGame。
6. 如需在线自动更新，请保留 portable.flag 与 data\\；内置更新器会自动保留您的配置与历史记录。
"""
    path.write_text(text, encoding="utf-8")


def main() -> int:
    parser = argparse.ArgumentParser(
        description="WatchGame Windows 双包（安装版 + 便携版）构建与 Inno Setup 打包脚本"
    )
    parser.add_argument(
        "--skip-build",
        action="store_true",
        help="跳过 cargo build --release，直接复用现有 WatchGame.exe",
    )
    args = parser.parse_args()

    root_dir = Path(__file__).resolve().parent.parent
    cargo_toml = root_dir / "Cargo.toml"
    dist_dir = root_dir / "dist"
    install_dir = dist_dir / "watchgame-install"
    portable_dir = dist_dir / "watchgame-portable"
    installer_dir = root_dir / "installer"
    iss_path = installer_dir / "watchgame.iss"
    isl_path = installer_dir / "ChineseSimplified.isl"

    version = parse_version(cargo_toml)
    numeric_version = derive_numeric_version(version)
    output_base = f"WatchGame-Setup-v{version}-windows-x64"
    installer_exe = dist_dir / f"{output_base}.exe"

    target_dir = Path(
        os.environ.get("CARGO_TARGET_DIR")
        or (Path(os.environ.get("TEMP") or tempfile.gettempdir()) / "wg-target-release")
    )
    release_exe = target_dir / "release" / "WatchGame.exe"

    print("==================================================")
    print(f"  WatchGame v{version} (numeric {numeric_version}) - Installer & Staging")
    print("==================================================")
    print(f"[探测] CARGO_TARGET_DIR: {target_dir}")

    cargo_exe = find_cargo()
    iscc_exe = find_iscc()
    print(f"[探测] Cargo: {cargo_exe or '未找到'}")
    print(f"[探测] ISCC: {iscc_exe or '未找到'}")

    missing: list[str] = []
    if not iscc_exe:
        missing.append("Inno Setup 6 编译器 (ISCC.exe)")
    if not args.skip_build and not cargo_exe:
        missing.append("Rust Cargo (cargo.exe)")
    if missing:
        print(f"\n[ERROR] 缺少以下构建/打包工具: {', '.join(missing)}", file=sys.stderr)
        return 1

    if not iss_path.is_file():
        print(f"\n[ERROR] 找不到 Inno Setup 脚本: {iss_path}", file=sys.stderr)
        return 1

    ensure_utf8_bom(iss_path)
    if isl_path.is_file():
        ensure_utf8_bom(isl_path)

    if args.skip_build:
        print(f"\n>>> [1/4] 跳过编译，复用现有 {release_exe}...")
    else:
        print("\n>>> [1/4] 正在执行 cargo build --release ...")
        assert cargo_exe is not None
        env = os.environ.copy()
        env["CARGO_TARGET_DIR"] = str(target_dir)
        subprocess.run(
            [str(cargo_exe), "build", "--release"], cwd=str(root_dir), env=env, check=True
        )

    if not release_exe.is_file():
        print(f"\n[ERROR] 未找到 Release 主程序: {release_exe}", file=sys.stderr)
        return 1

    license_src = root_dir / "LICENSE"
    readme_src = root_dir / "README.md"

    print("\n>>> [2/4] 正在准备安装版暂存目录 dist/watchgame-install ...")
    if install_dir.exists():
        shutil.rmtree(install_dir)
    install_dir.mkdir(parents=True, exist_ok=True)
    shutil.copy2(release_exe, install_dir / "WatchGame.exe")
    if license_src.is_file():
        shutil.copy2(license_src, install_dir / "LICENSE")
    if readme_src.is_file():
        shutil.copy2(readme_src, install_dir / "README.md")
    ensure_pawnio_modules(install_dir / "modules")
    if (install_dir / "portable.flag").exists():
        (install_dir / "portable.flag").unlink()
    exe_mb = (install_dir / "WatchGame.exe").stat().st_size / (1024 * 1024)
    print(f"  [OK] WatchGame.exe ({exe_mb:.2f} MB), LICENSE, README.md, modules\\（不含 portable.flag）")

    print("\n>>> [3/4] 正在准备便携版暂存目录 dist/watchgame-portable ...")
    if portable_dir.exists():
        shutil.rmtree(portable_dir)
    portable_dir.mkdir(parents=True, exist_ok=True)
    shutil.copy2(release_exe, portable_dir / "WatchGame.exe")
    (portable_dir / "portable.flag").write_text("", encoding="utf-8")
    write_portable_readme(portable_dir / "使用说明.txt", version)
    if license_src.is_file():
        shutil.copy2(license_src, portable_dir / "LICENSE")
    ensure_pawnio_modules(portable_dir / "modules")
    print("  [OK] WatchGame.exe, portable.flag, 使用说明.txt, LICENSE, modules\\")

    print("\n>>> [4/4] 正在调用 Inno Setup 编译安装版...")
    assert iscc_exe is not None
    dist_dir.mkdir(parents=True, exist_ok=True)
    if installer_exe.exists():
        installer_exe.unlink()

    iscc_cmd = [
        str(iscc_exe),
        f"/DMyAppVersion={version}",
        f"/DMyNumericVersion={numeric_version}",
        f"/DSourceDir={install_dir}",
        f"/DOutputDir={dist_dir}",
        f"/DOutputBaseFilename={output_base}",
        str(iss_path),
    ]
    subprocess.run(iscc_cmd, check=True)

    if not installer_exe.is_file():
        print(f"\n[ERROR] 未生成预期安装包: {installer_exe}", file=sys.stderr)
        return 1

    size_bytes = installer_exe.stat().st_size
    sha256 = calc_sha256(installer_exe)
    print("\n==================================================")
    print(f"  安装包打包完成: {installer_exe}")
    print(f"  文件大小: {size_bytes / (1024 * 1024):.2f} MB ({size_bytes} bytes)")
    print(f"  SHA-256: {sha256}")
    print("==================================================")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
