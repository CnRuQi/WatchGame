import argparse
import hashlib
import os
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path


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
5. 如需在线自动更新，请保留 portable.flag 与 data\\；内置更新器会自动保留您的配置与历史记录。
"""
    path.write_text(text, encoding="utf-8")


def main() -> int:
    parser = argparse.ArgumentParser(description="WatchGame Windows 双包（安装版 + 便携版）构建与 Inno Setup 打包脚本")
    parser.add_argument("--skip-build", action="store_true", help="跳过 cargo build --release，直接复用现有 WatchGame.exe")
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
        subprocess.run([str(cargo_exe), "build", "--release"], cwd=str(root_dir), env=env, check=True)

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
    if (install_dir / "portable.flag").exists():
        (install_dir / "portable.flag").unlink()
    exe_mb = (install_dir / "WatchGame.exe").stat().st_size / (1024 * 1024)
    print(f"  [OK] WatchGame.exe ({exe_mb:.2f} MB), LICENSE, README.md（不含 portable.flag）")

    print("\n>>> [3/4] 正在准备便携版暂存目录 dist/watchgame-portable ...")
    if portable_dir.exists():
        shutil.rmtree(portable_dir)
    portable_dir.mkdir(parents=True, exist_ok=True)
    shutil.copy2(release_exe, portable_dir / "WatchGame.exe")
    (portable_dir / "portable.flag").write_text("", encoding="utf-8")
    write_portable_readme(portable_dir / "使用说明.txt", version)
    if license_src.is_file():
        shutil.copy2(license_src, portable_dir / "LICENSE")
    print("  [OK] WatchGame.exe, portable.flag, 使用说明.txt, LICENSE")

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
