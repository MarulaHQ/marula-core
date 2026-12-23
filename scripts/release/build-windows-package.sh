#!/usr/bin/env bash
# Build the Windows NSIS package for `winget install MarulaHQ.Marula`.
#
#   scripts/release/build-windows-package.sh \
#     --version 0.8.0 --release-dir marula-0.8.0-windows-x64 --out dist/packages
#
# The installer puts the CLI and installer app beside the deploy tree, adds the
# install directory to the user PATH and registers an uninstaller. It never
# writes marula.env or starts a stack. Silent install is `/S`, which is what
# the winget manifest passes.
set -euo pipefail

say() { printf '==> %s\n' "$*"; }
die() { printf 'build-windows-package: %s\n' "$*" >&2; exit 1; }

usage() {
  cat <<'EOF'
usage: build-windows-package.sh --version X.Y.Z --release-dir DIR --out DIR
EOF
}

VERSION=""
RELEASE_DIR=""
OUT=""
while [ $# -gt 0 ]; do
  case "$1" in
    --version) [ $# -ge 2 ] || die "--version needs a value"; VERSION=$2; shift 2 ;;
    --release-dir) [ $# -ge 2 ] || die "--release-dir needs a value"; RELEASE_DIR=$2; shift 2 ;;
    --out) [ $# -ge 2 ] || die "--out needs a value"; OUT=$2; shift 2 ;;
    -h|--help) usage; exit 0 ;;
    *) die "unknown argument $1" ;;
  esac
done

[ -n "$VERSION" ] || die "--version is required"
printf '%s' "$VERSION" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+([-+][0-9A-Za-z.-]+)?$' ||
  die "--version must be semver without a leading v (got $VERSION)"
[ -n "$RELEASE_DIR" ] || die "--release-dir is required"
[ -d "$RELEASE_DIR" ] || die "release directory is missing: $RELEASE_DIR"
RELEASE_DIR=$(cd "$RELEASE_DIR" && pwd)
[ -n "$OUT" ] || die "--out is required"
mkdir -p "$OUT"
OUT=$(cd "$OUT" && pwd)
command -v makensis >/dev/null 2>&1 || die "makensis is required to build the Windows package"

for required in marula.exe installers/portable/marula-installer.exe deploy/docker-compose.yml apps/installer/dist/index.html release.json; do
  [ -e "$RELEASE_DIR/$required" ] || die "the release tree is missing $required"
done

WORK=$(mktemp -d "${TMPDIR:-/tmp}/marula-winpkg.XXXXXX")
trap 'rm -rf "$WORK"' EXIT

out_file="$OUT/marula-${VERSION}-windows-x64-setup.exe"
nsi="$WORK/installer.nsi"
tmpl="$WORK/installer.nsi.in"
sed_escape() { printf '%s' "$1" | sed 's/[\\&|]/\\&/g'; }
cat >"$tmpl" <<'NSIS'
Unicode True
!include "LogicLib.nsh"
!include "StrFunc.nsh"
${StrRep}
${UnStrRep}
!define APPNAME "Marula"
!define VERSION "@@VERSION@@"
!define UNINST_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\Marula"

Name "${APPNAME} ${VERSION}"
OutFile "@@OUTFILE@@"
InstallDir "$LOCALAPPDATA\Programs\Marula"
InstallDirRegKey HKCU "${UNINST_KEY}" "InstallLocation"
RequestExecutionLevel user
SetCompressor /SOLID lzma

Page directory
Page instfiles

UninstPage uninstConfirm
UninstPage instfiles

Function NormalizePath
  Exch $R0
  Push $R1
  Push $R2
  ${StrRep} $R0 "$R0" '"' ""
  StrLen $R1 "$R0"
  ${If} $R1 > 1
    IntOp $R1 $R1 - 1
    StrCpy $R2 "$R0" 1 $R1
    ${If} $R2 == '\'
      StrCpy $R0 "$R0" $R1
    ${EndIf}
  ${EndIf}
  Pop $R2
  Pop $R1
  Exch $R0
FunctionEnd

Function un.NormalizePath
  Exch $R0
  Push $R1
  Push $R2
  ${UnStrRep} $R0 "$R0" '"' ""
  StrLen $R1 "$R0"
  ${If} $R1 > 1
    IntOp $R1 $R1 - 1
    StrCpy $R2 "$R0" 1 $R1
    ${If} $R2 == '\'
      StrCpy $R0 "$R0" $R1
    ${EndIf}
  ${EndIf}
  Pop $R2
  Pop $R1
  Exch $R0
FunctionEnd

Section "Install"
  SetOutPath "$INSTDIR"
  File "@@RELEASE@@/marula.exe"
  File "@@RELEASE@@/installers/portable/marula-installer.exe"
  File "@@RELEASE@@/release.json"
  File "@@RELEASE@@/env.example"
  File "@@RELEASE@@/gen-env.sh"
  File "@@RELEASE@@/install.sh"
  File "@@RELEASE@@/LICENSE"
  File "@@RELEASE@@/README.md"

  SetOutPath "$INSTDIR\deploy"
  File /r "@@RELEASE@@/deploy/*"
  SetOutPath "$INSTDIR\apps\installer\dist"
  File /r "@@RELEASE@@/apps/installer/dist/*"

  WriteUninstaller "$INSTDIR\Uninstall.exe"

  CreateDirectory "$SMPROGRAMS\Marula"
  CreateShortCut "$SMPROGRAMS\Marula\Marula Installer.lnk" "$INSTDIR\marula-installer.exe"

  WriteRegStr HKCU "${UNINST_KEY}" "DisplayName" "${APPNAME}"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINST_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINST_KEY}" "UninstallString" '"$INSTDIR\Uninstall.exe"'
  WriteRegStr HKCU "${UNINST_KEY}" "QuietUninstallString" '"$INSTDIR\Uninstall.exe" /S'
  WriteRegDWORD HKCU "${UNINST_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINST_KEY}" "NoRepair" 1

  ClearErrors
  ReadRegStr $0 HKCU "Environment" "Path"
  IfErrors install_path_read_failed
  StrCpy $R6 "$INSTDIR"
  Push "$R6"
  Call NormalizePath
  Pop $R6
  StrCpy $R3 0
  StrCpy $R0 "$0"
  install_path_scan:
    StrLen $R4 "$R0"
    ${If} $R4 == 0
      Goto install_path_scan_done
    ${EndIf}
    StrCpy $R1 ""
  install_path_entry:
    StrLen $R4 "$R0"
    ${If} $R4 == 0
      Push "$R1"
      Call NormalizePath
      Pop $R1
      ${If} $R1 == "$R6"
        StrCpy $R3 1
      ${EndIf}
      Goto install_path_scan_done
    ${EndIf}
    StrCpy $R2 "$R0" 1
    IntOp $R4 $R4 - 1
    StrCpy $R0 "$R0" $R4 1
    ${If} $R2 == ";"
      Push "$R1"
      Call NormalizePath
      Pop $R1
      ${If} $R1 == "$R6"
        StrCpy $R3 1
        Goto install_path_scan_done
      ${EndIf}
      Goto install_path_scan
    ${EndIf}
    StrCpy $R1 "$R1$R2"
    Goto install_path_entry
  install_path_scan_done:
    ${If} $R3 == 0
      ${If} $0 == ""
        WriteRegExpandStr HKCU "Environment" "Path" "$INSTDIR"
      ${Else}
        StrLen $R4 "$0"
        StrLen $R5 "$INSTDIR"
        IntOp $R4 $R4 + $R5
        IntOp $R4 $R4 + 1
        ${If} $R4 > 1023
          DetailPrint "The user PATH is too long to extend safely; left it unchanged. Add $INSTDIR to PATH manually."
          Goto install_path_done
        ${EndIf}
        WriteRegExpandStr HKCU "Environment" "Path" "$0;$INSTDIR"
      ${EndIf}
    ${EndIf}
    Goto install_path_done
  install_path_read_failed:
    StrCpy $3 0
  install_path_enum:
    ClearErrors
    EnumRegValue $4 HKCU "Environment" $3
    IfErrors install_path_missing
    StrCmp $4 "Path" install_path_unreadable
    IntOp $3 $3 + 1
    Goto install_path_enum
  install_path_missing:
    WriteRegExpandStr HKCU "Environment" "Path" "$INSTDIR"
    Goto install_path_done
  install_path_unreadable:
    DetailPrint "The user PATH is too long to read; left it unchanged. Add $INSTDIR to PATH manually."
  install_path_done:
    System::Call 'user32::SendMessageTimeout(i 0xFFFF, i 0x001A, i 0, t "Environment", i 0, i 1000, *i .r0)'
SectionEnd

Section "Uninstall"
  Delete "$INSTDIR\marula.exe"
  Delete "$INSTDIR\marula-installer.exe"
  Delete "$INSTDIR\release.json"
  Delete "$INSTDIR\env.example"
  Delete "$INSTDIR\gen-env.sh"
  Delete "$INSTDIR\install.sh"
  Delete "$INSTDIR\LICENSE"
  Delete "$INSTDIR\README.md"
  RMDir /r "$INSTDIR\deploy"
  RMDir /r "$INSTDIR\apps"
  Delete "$SMPROGRAMS\Marula\Marula Installer.lnk"
  RMDir "$SMPROGRAMS\Marula"
  DeleteRegKey HKCU "${UNINST_KEY}"
  ClearErrors
  ReadRegStr $0 HKCU "Environment" "Path"
  IfErrors uninstall_path_done
  StrCpy $R6 "$INSTDIR"
  Push "$R6"
  Call un.NormalizePath
  Pop $R6
  StrCpy $R0 "$0"
  StrCpy $R8 ""
  StrCpy $R9 0
  uninstall_path_scan:
    StrLen $R4 "$R0"
    ${If} $R4 == 0
      Goto uninstall_path_write
    ${EndIf}
    StrCpy $R1 ""
  uninstall_path_entry:
    StrLen $R4 "$R0"
    ${If} $R4 == 0
      Goto uninstall_path_end_entry
    ${EndIf}
    StrCpy $R2 "$R0" 1
    IntOp $R4 $R4 - 1
    StrCpy $R0 "$R0" $R4 1
    ${If} $R2 == ";"
      Goto uninstall_path_delim_entry
    ${EndIf}
    StrCpy $R1 "$R1$R2"
    Goto uninstall_path_entry
  uninstall_path_end_entry:
    StrCpy $R5 "$R1"
    Push "$R1"
    Call un.NormalizePath
    Pop $R1
    ${If} $R1 != "$R6"
      ${If} $R9 == 0
        StrCpy $R8 "$R5"
        StrCpy $R9 1
      ${Else}
        StrCpy $R8 "$R8;$R5"
      ${EndIf}
    ${EndIf}
    Goto uninstall_path_write
  uninstall_path_delim_entry:
    StrCpy $R5 "$R1"
    Push "$R1"
    Call un.NormalizePath
    Pop $R1
    ${If} $R1 != "$R6"
      ${If} $R9 == 0
        StrCpy $R8 "$R5"
        StrCpy $R9 1
      ${Else}
        StrCpy $R8 "$R8;$R5"
      ${EndIf}
    ${EndIf}
    Goto uninstall_path_scan
  uninstall_path_write:
    WriteRegExpandStr HKCU "Environment" "Path" "$R8"
  uninstall_path_done:
    System::Call 'user32::SendMessageTimeout(i 0xFFFF, i 0x001A, i 0, t "Environment", i 0, i 1000, *i .r0)'
  Delete "$INSTDIR\Uninstall.exe"
  RMDir "$INSTDIR"
  DetailPrint "Marula package files removed. Deployments, marula.env and data were left in place; marula uninstall --purge removes an instance."
SectionEnd
NSIS
sed -e "s|@@VERSION@@|$(sed_escape "$VERSION")|g" \
  -e "s|@@OUTFILE@@|$(sed_escape "$out_file")|g" \
  -e "s|@@RELEASE@@|$(sed_escape "$RELEASE_DIR")|g" \
  "$tmpl" >"$nsi"
makensis -V2 "$nsi"
[ -s "$out_file" ] || die "makensis produced no installer"
say "built $out_file"
