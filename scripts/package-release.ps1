#Requires -Version 7.0

param(
    [string]$BuildDirectory = 'target\github-release-build',
    [switch]$Offline
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$buildFlags = @('--locked')
if ($Offline) { $buildFlags += '--offline' }

Push-Location -LiteralPath $root
try {
    $buildDirectory = [IO.Path]::GetFullPath($BuildDirectory, $root)
    $cargoDirectory = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
    $previousStrip = $env:CARGO_PROFILE_RELEASE_STRIP
    $previousFlags = $env:CARGO_ENCODED_RUSTFLAGS
    try {
        $env:CARGO_PROFILE_RELEASE_STRIP = 'symbols'
        $env:CARGO_ENCODED_RUSTFLAGS = @(
            "--remap-path-prefix=$root=/src/white-fox-note",
            "--remap-path-prefix=$cargoDirectory=/cargo"
        ) -join [char]31
        cargo build --release --target-dir $buildDirectory @buildFlags
        if ($LASTEXITCODE -ne 0) { throw 'Release build failed' }
    } finally {
        $env:CARGO_PROFILE_RELEASE_STRIP = $previousStrip
        $env:CARGO_ENCODED_RUSTFLAGS = $previousFlags
    }

    $target = (rustc -vV | Where-Object { $_ -like 'host: *' }) -replace '^host: '
    $metadataJson = cargo metadata --format-version 1 --filter-platform $target @buildFlags
    if ($LASTEXITCODE -ne 0) { throw 'Cannot read Cargo dependency metadata' }
    $metadata = $metadataJson | ConvertFrom-Json -Depth 100
    $app = $metadata.packages | Where-Object id -eq $metadata.resolve.root
    $version = "v$($app.version)"

    $exe = Join-Path $buildDirectory 'release\white-fox-note.exe'
    $bytes = [IO.File]::ReadAllBytes($exe)
    $header = [BitConverter]::ToInt32($bytes, 0x3c)
    if ($bytes[0] -ne 0x4d -or $bytes[1] -ne 0x5a -or
        [BitConverter]::ToUInt16($bytes, $header + 4) -ne 0x8664 -or
        [BitConverter]::ToUInt16($bytes, $header + 92) -ne 2) {
        throw 'Expected a Windows x64 GUI executable'
    }
    $binaryText = [Text.Encoding]::Latin1.GetString($bytes)
    foreach ($path in @($root, $env:USERPROFILE)) {
        if ($binaryText.Contains($path, 'OrdinalIgnoreCase') -or
            $binaryText.Contains($path.Replace('\', '/'), 'OrdinalIgnoreCase')) {
            throw 'The executable embeds a local workspace or profile path'
        }
    }

    $distribution = Join-Path $root "target\releases\$version"
    $stage = Join-Path $distribution 'package'
    New-Item -ItemType Directory -Path $stage -Force | Out-Null
    $projectLicense = Join-Path $stage 'LICENSE.txt'
    Copy-Item -LiteralPath .\LICENSE -Destination $projectLicense

    $packages = @{}
    $nodes = @{}
    foreach ($package in $metadata.packages) { $packages[$package.id] = $package }
    foreach ($node in $metadata.resolve.nodes) { $nodes[$node.id] = $node }
    $queue = [Collections.Generic.Queue[string]]::new()
    $resolved = [Collections.Generic.HashSet[string]]::new()
    $queue.Enqueue($metadata.resolve.root)
    while ($queue.Count) {
        $id = $queue.Dequeue()
        if (-not $resolved.Add($id)) { continue }
        foreach ($dep in $nodes[$id].deps) {
            if ($dep.dep_kinds | Where-Object { $null -eq $_.kind }) { $queue.Enqueue($dep.pkg) }
        }
    }

    $notices = Join-Path $stage 'THIRD-PARTY-NOTICES.txt'
    $writer = [IO.StreamWriter]::new($notices, $false, [Text.UTF8Encoding]::new($false))
    $included = @{}
    try {
        $writer.WriteLine("White Fox Note $version third-party notices")
        $writer.WriteLine('DisplayWeave uses MIT. See DisplayWeave-LICENSE.txt.')
        $writer.WriteLine("Slint attribution: https://github.com/mx-mixed/white-fox-note/releases/tag/$version")
        $markdownSource = 'https://github.com/Don-Moahskarton/slint/tree/32bcdbda27a429851e3730f1e20a0b20b1dac48f'
        $writer.WriteLine("MarkdownEditor widget and controller ($markdownSource/ui-libraries/markdown)")
        $writer.WriteLine([IO.File]::ReadAllText((Join-Path $root 'vendor/MarkdownEditor-MIT.txt')))
        $runtime = $resolved | Where-Object { $_ -ne $metadata.resolve.root } |
            ForEach-Object { $packages[$_] } | Sort-Object name, version
        foreach ($package in $runtime) {
            $dir = Split-Path -Parent $package.manifest_path
            $label = "$($package.name) $($package.version)"
            $writer.WriteLine()
            $writer.WriteLine("===== $label =====")
            if ($package.name -eq 'i-slint-markdown') {
                $writer.WriteLine("Source: $markdownSource/internal/markdown")
                $writer.WriteLine("Adapted for White Fox Note: https://github.com/mx-mixed/white-fox-note/tree/$version/vendor/md-core")
            } else {
                $writer.WriteLine("Source: https://crates.io/crates/$($package.name)/$($package.version)")
            }
            if ($package.license -like '*LicenseRef-Slint-Royalty-free-2.0*') {
                $writer.WriteLine('LicenseRef-Slint-Royalty-free-2.0')
                $files = @(Get-Item -LiteralPath (Join-Path $dir 'LICENSES\LicenseRef-Slint-Royalty-free-2.0.md'))
            } else {
                $writer.WriteLine($package.license)
                $files = @(Get-ChildItem -LiteralPath $dir -File | Where-Object {
                    $_.Name -match '^(LICEN[CS]E|COPYING|COPYRIGHT|NOTICE|UNLICENSE)([^A-Za-z]|$)'
                })
                $licenseDirectory = Join-Path $dir 'LICENSES'
                if (Test-Path -LiteralPath $licenseDirectory -PathType Container) {
                    $files += @(Get-ChildItem -LiteralPath $licenseDirectory -File)
                }
            }
            if ($package.license_file) { $files += @(Get-Item -LiteralPath (Join-Path $dir $package.license_file)) }
            if ($package.name -eq 'i-slint-common') {
                $files += @(Get-Item -LiteralPath (Join-Path $dir 'sharedfontique\Inter-VariableFont.ttf.license'))
            }
            foreach ($file in ($files | Sort-Object FullName -Unique)) {
                $hash = (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash
                if (-not $included.ContainsKey($hash)) {
                    $included[$hash] = "$label ($($file.Name))"
                    $writer.WriteLine()
                    $writer.WriteLine($file.Name)
                    $writer.WriteLine([IO.File]::ReadAllText($file.FullName))
                } else {
                    $writer.WriteLine("$($file.Name) also appears in $($included[$hash]).")
                }
            }
        }
    } finally {
        $writer.Dispose()
    }

    $rustDocs = Join-Path (rustc --print sysroot) 'share\doc\rust'
    $rustNotices = Join-Path $stage 'rust-notices'
    $rustLicenseDirectory = Join-Path $rustNotices 'licenses'
    New-Item -ItemType Directory -Path $rustLicenseDirectory -Force | Out-Null
    Copy-Item -LiteralPath (Join-Path $rustDocs 'COPYRIGHT-library.html') -Destination $rustNotices
    Get-ChildItem -LiteralPath (Join-Path $rustDocs 'licenses') -File |
        Copy-Item -Destination $rustLicenseDirectory

    $zip = Join-Path $distribution "white-fox-note-$version-windows-x64.zip"
    $contents = @($exe, $projectLicense, '.\engine\DisplayWeave-LICENSE.txt', $notices, $rustNotices)
    Compress-Archive -LiteralPath $contents -DestinationPath $zip -CompressionLevel Optimal -Force
    Get-FileHash -LiteralPath $zip -Algorithm SHA256
} finally {
    Pop-Location
}
