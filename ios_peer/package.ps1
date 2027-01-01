# Packages the bridge as ios_peer\ios_peer.exe, which the Windows app starts.
# usage: package.ps1 -Python <venv python with the dependencies, grpcio-tools and pyinstaller> -Out <folder>
param([Parameter(Mandatory)][string]$Python, [Parameter(Mandatory)][string]$Out)
$ErrorActionPreference = 'Stop'
$work = Join-Path ([IO.Path]::GetTempPath()) 'ios_peer_package'
New-Item -ItemType Directory -Force $work, $Out | Out-Null
& $Python "$PSScriptRoot\generate_proto.py"
if ($LASTEXITCODE) { throw 'generating message_pb2.py failed' }
Set-Content "$work\launch.py" "import sys`nfrom ios_peer.__main__ import main`nsys.exit(main())"
& $Python -m PyInstaller --noconfirm --log-level ERROR --onedir --console --name ios_peer `
    --paths $PSScriptRoot --specpath $work --workpath "$work\build" --distpath $Out `
    --collect-submodules pymobiledevice3 --collect-data pymobiledevice3 --copy-metadata pymobiledevice3 `
    --collect-all pytun_pmd3 --collect-all pytcp --copy-metadata pyimg4 `
    --exclude-module grpc_tools --exclude-module pytest --exclude-module IPython "$work\launch.py"
if ($LASTEXITCODE) { throw 'PyInstaller failed' }
