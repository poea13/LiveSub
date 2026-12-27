param(
    [string]$SourceImage = "",
    [string]$EmbedExe = "",
    [switch]$GenerateAssets
)

$ErrorActionPreference = "Stop"
$repoRoot = Split-Path -Parent $PSScriptRoot
if ([string]::IsNullOrWhiteSpace($SourceImage)) {
    $SourceImage = Join-Path $repoRoot "assets\icon_master.jpg"
}
Add-Type -AssemblyName System.Drawing

function New-RoundedRectPath {
    param([float]$x, [float]$y, [float]$w, [float]$h, [float]$r)
    $path = New-Object System.Drawing.Drawing2D.GraphicsPath
    if ($r -le 0.5) {
        $path.AddRectangle((New-Object System.Drawing.RectangleF($x, $y, $w, $h)))
        return $path
    }
    $d = [Math]::Min($r * 2.0, [Math]::Min($w, $h))
    $path.AddArc($x, $y, $d, $d, 180, 90)
    $path.AddArc($x + $w - $d, $y, $d, $d, 270, 90)
    $path.AddArc($x + $w - $d, $y + $h - $d, $d, $d, 0, 90)
    $path.AddArc($x, $y + $h - $d, $d, $d, 90, 90)
    $path.CloseFigure()
    return $path
}

function New-RoundedIconBitmap {
    param(
        [System.Drawing.Image]$Src,
        [int]$Size,
        [float]$CornerRatio = 0.22
    )
    $bmp = New-Object System.Drawing.Bitmap($Size, $Size, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::AntiAlias
    $g.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
    $g.PixelOffsetMode = [System.Drawing.Drawing2D.PixelOffsetMode]::HighQuality
    $g.CompositingQuality = [System.Drawing.Drawing2D.CompositingQuality]::HighQuality
    $g.Clear([System.Drawing.Color]::Transparent)

    $radius = $Size * $CornerRatio
    $clipPath = New-RoundedRectPath -x 0 -y 0 -w $Size -h $Size -r $radius
    $g.SetClip($clipPath)

    # Center-crop square source if aspect ratio isn't 1:1
    $srcMin = [Math]::Min($Src.Width, $Src.Height)
    $sx = [int](($Src.Width - $srcMin) / 2)
    $sy = [int](($Src.Height - $srcMin) / 2)
    $destRect = New-Object System.Drawing.Rectangle(0, 0, $Size, $Size)
    $srcRect = New-Object System.Drawing.Rectangle($sx, $sy, $srcMin, $srcMin)
    $g.DrawImage($Src, $destRect, $srcRect, [System.Drawing.GraphicsUnit]::Pixel)

    $clipPath.Dispose()
    $g.Dispose()
    return $bmp
}

function Save-PngBytes {
    param([System.Drawing.Bitmap]$Bmp)
    $ms = New-Object System.IO.MemoryStream
    $Bmp.Save($ms, [System.Drawing.Imaging.ImageFormat]::Png)
    $bytes = $ms.ToArray()
    $ms.Dispose()
    return ,$bytes
}

function Ensure-ParentDir {
    param([string]$FilePath)
    $dir = Split-Path -Parent $FilePath
    if ($dir -and -not (Test-Path $dir)) {
        New-Item -ItemType Directory -Path $dir -Force | Out-Null
    }
}

function Write-MultiSizeIco {
    param(
        [System.Drawing.Image]$Src,
        [int[]]$Sizes,
        [string]$OutPath
    )
    Ensure-ParentDir $OutPath
    $entries = @()
    foreach ($sz in $Sizes) {
        $bmp = New-RoundedIconBitmap -Src $Src -Size $sz -CornerRatio 0.22
        $png = Save-PngBytes -Bmp $bmp
        $bmp.Dispose()
        $entries += [PSCustomObject]@{
            Size = $sz
            Data = $png
        }
    }

    $fs = [System.IO.File]::Open($OutPath, [System.IO.FileMode]::Create, [System.IO.FileAccess]::Write)
    $bw = New-Object System.IO.BinaryWriter($fs)
    # ICONDIR header (6 bytes)
    $bw.Write([uint16]0)
    $bw.Write([uint16]1)
    $bw.Write([uint16]$entries.Count)

    $offset = 6 + (16 * $entries.Count)
    foreach ($e in $entries) {
        $dimByte = if ($e.Size -ge 256) { [byte]0 } else { [byte]$e.Size }
        $bw.Write($dimByte)            # bWidth
        $bw.Write($dimByte)            # bHeight
        $bw.Write([byte]0)             # bColorCount
        $bw.Write([byte]0)             # bReserved
        $bw.Write([uint16]1)           # wPlanes
        $bw.Write([uint16]32)          # wBitCount
        $bw.Write([uint32]$e.Data.Length) # dwBytesInRes
        $bw.Write([uint32]$offset)     # dwImageOffset
        $offset += $e.Data.Length
    }
    foreach ($e in $entries) {
        $bw.Write($e.Data)
    }
    $bw.Close()
    $fs.Close()
}

function New-TvBanner {
    param(
        [System.Drawing.Image]$Src,
        [string]$OutPath
    )
    Ensure-ParentDir $OutPath
    $w = 640
    $h = 360
    $bmp = New-Object System.Drawing.Bitmap($w, $h, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::AntiAlias
    $g.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
    $g.TextRenderingHint = [System.Drawing.Text.TextRenderingHint]::ClearTypeGridFit

    # Base dark obsidian background
    $bgRect = New-Object System.Drawing.Rectangle(0, 0, $w, $h)
    $bgBrush = New-Object System.Drawing.Drawing2D.LinearGradientBrush(
        $bgRect,
        [System.Drawing.Color]::FromArgb(255, 13, 16, 23),
        [System.Drawing.Color]::FromArgb(255, 22, 27, 38),
        35.0
    )
    $g.FillRectangle($bgBrush, $bgRect)
    $bgBrush.Dispose()

    # Subtle radial glow behind icon emblem
    $glowPath = New-Object System.Drawing.Drawing2D.GraphicsPath
    $glowPath.AddEllipse(-20, 20, 380, 320)
    $pgb = New-Object System.Drawing.Drawing2D.PathGradientBrush($glowPath)
    $pgb.CenterColor = [System.Drawing.Color]::FromArgb(65, 56, 189, 248)
    $pgb.SurroundColors = @([System.Drawing.Color]::FromArgb(0, 13, 16, 23))
    $g.FillPath($pgb, $glowPath)
    $pgb.Dispose()
    $glowPath.Dispose()

    # Left rounded icon emblem (216x216 at x=64, y=72)
    $iconBmp = New-RoundedIconBitmap -Src $Src -Size 216 -CornerRatio 0.22
    $g.DrawImage($iconBmp, 64, 72, 216, 216)
    $iconBmp.Dispose()

    # Subtle rim around emblem
    $rimPath = New-RoundedRectPath -x 64 -y 72 -w 216 -h 216 -r (216 * 0.22)
    $rimPen = New-Object System.Drawing.Pen([System.Drawing.Color]::FromArgb(55, 148, 163, 184), 1.5)
    $g.DrawPath($rimPen, $rimPath)
    $rimPen.Dispose()
    $rimPath.Dispose()

    # Right title + subtitle (ASCII-escaped Chinese characters for PS 5.1 safety)
    $titleFont = New-Object System.Drawing.Font("Segoe UI", 40, [System.Drawing.FontStyle]::Bold, [System.Drawing.GraphicsUnit]::Pixel)
    $titleBrush = New-Object System.Drawing.SolidBrush([System.Drawing.Color]::FromArgb(255, 248, 250, 252))
    $g.DrawString("LiveSub TV", $titleFont, $titleBrush, 308, 128)
    $titleFont.Dispose()
    $titleBrush.Dispose()

    $subText = -join @(
        [char]0x5C40, [char]0x57DF, [char]0x7F51, ' ', 'AI', ' ',
        [char]0x53CC, [char]0x8BED, [char]0x5B57, [char]0x5E55
    )
    $subFont = New-Object System.Drawing.Font("Microsoft YaHei UI", 20, [System.Drawing.FontStyle]::Regular, [System.Drawing.GraphicsUnit]::Pixel)
    $subBrush = New-Object System.Drawing.SolidBrush([System.Drawing.Color]::FromArgb(230, 148, 210, 248))
    $g.DrawString($subText, $subFont, $subBrush, 311, 188)
    $subFont.Dispose()
    $subBrush.Dispose()

    # Bottom cyan-to-violet thin accent bar
    $barRect = New-Object System.Drawing.Rectangle(0, ($h - 6), $w, 6)
    $barBrush = New-Object System.Drawing.Drawing2D.LinearGradientBrush(
        $barRect,
        [System.Drawing.Color]::FromArgb(255, 34, 211, 238),
        [System.Drawing.Color]::FromArgb(255, 139, 92, 246),
        0.0
    )
    $g.FillRectangle($barBrush, $barRect)
    $barBrush.Dispose()

    $g.Dispose()
    $bmp.Save($OutPath, [System.Drawing.Imaging.ImageFormat]::Png)
    $bmp.Dispose()
}

function Embed-IcoIntoExe {
    param(
        [string]$ExePath,
        [string]$IcoPath
    )
    if (-not ("PeIconWriter" -as [type])) {
        Add-Type -TypeDefinition @"
using System;
using System.IO;
using System.Runtime.InteropServices;

public static class PeIconWriter {
    [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    private static extern IntPtr BeginUpdateResourceW(string pFileName, bool bDeleteExistingResources);

    [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    private static extern bool UpdateResourceW(
        IntPtr hUpdate,
        IntPtr lpType,
        IntPtr lpName,
        ushort wLanguage,
        byte[] lpData,
        uint cbData
    );

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool EndUpdateResourceW(IntPtr hUpdate, bool fDiscard);

    public static void Embed(string exePath, string icoPath) {
        byte[] ico = File.ReadAllBytes(icoPath);
        if (ico.Length < 6) throw new InvalidDataException("Invalid ICO file");
        ushort reserved = BitConverter.ToUInt16(ico, 0);
        ushort type = BitConverter.ToUInt16(ico, 2);
        ushort count = BitConverter.ToUInt16(ico, 4);
        if (reserved != 0 || type != 1 || count == 0)
            throw new InvalidDataException("ICO header mismatch");

        IntPtr hUpdate = BeginUpdateResourceW(exePath, false);
        if (hUpdate == IntPtr.Zero)
            throw new System.ComponentModel.Win32Exception(Marshal.GetLastWin32Error(), "BeginUpdateResourceW failed");

        bool committed = false;
        try {
            byte[] group = new byte[6 + count * 14];
            Array.Copy(ico, 0, group, 0, 6);

            for (int i = 0; i < count; i++) {
                int entryOff = 6 + i * 16;
                uint size = BitConverter.ToUInt32(ico, entryOff + 8);
                uint dataOff = BitConverter.ToUInt32(ico, entryOff + 12);
                byte[] img = new byte[size];
                Array.Copy(ico, dataOff, img, 0, size);

                ushort iconId = (ushort)(i + 1);
                if (!UpdateResourceW(hUpdate, (IntPtr)3, (IntPtr)iconId, 1033, img, size))
                    throw new System.ComponentModel.Win32Exception(Marshal.GetLastWin32Error(), "UpdateResourceW RT_ICON failed");

                int grpOff = 6 + i * 14;
                Array.Copy(ico, entryOff, group, grpOff, 12);
                byte[] idBytes = BitConverter.GetBytes(iconId);
                group[grpOff + 12] = idBytes[0];
                group[grpOff + 13] = idBytes[1];
            }

            if (!UpdateResourceW(hUpdate, (IntPtr)14, (IntPtr)1, 1033, group, (uint)group.Length))
                throw new System.ComponentModel.Win32Exception(Marshal.GetLastWin32Error(), "UpdateResourceW RT_GROUP_ICON failed");

            if (!EndUpdateResourceW(hUpdate, false))
                throw new System.ComponentModel.Win32Exception(Marshal.GetLastWin32Error(), "EndUpdateResourceW failed");
            committed = true;
        } finally {
            if (!committed) {
                EndUpdateResourceW(hUpdate, true);
            }
        }
    }
}
"@
    }

    [PeIconWriter]::Embed($ExePath, $IcoPath)
    $extracted = [System.Drawing.Icon]::ExtractAssociatedIcon($ExePath)
    if ($null -eq $extracted) {
        throw "Verification failed: ExtractAssociatedIcon returned null for $ExePath"
    }
    Write-Host ("Embedded icon verified: {0}x{1} in {2}" -f $extracted.Width, $extracted.Height, $ExePath)
    $extracted.Dispose()
}

$icoPath = Join-Path $repoRoot "assets\livesub.ico"

if ($GenerateAssets -or -not (Test-Path $icoPath)) {
    if (-not (Test-Path $SourceImage)) {
        throw "Source image not found: $SourceImage"
    }
    $src = [System.Drawing.Image]::FromFile($SourceImage)
    try {
        # 1. Windows multi-size ICO (Vista+ PNG-in-ICO)
        Write-MultiSizeIco -Src $src -Sizes @(16, 24, 32, 48, 64, 128, 256) -OutPath $icoPath
        Write-Host ("Generated ICO: {0} ({1} bytes)" -f $icoPath, (Get-Item $icoPath).Length)

        # 2. Web Console Favicon (64x64 rounded PNG)
        $favPath = Join-Path $repoRoot "apps\node-windows\assets\favicon.png"
        Ensure-ParentDir $favPath
        $favBmp = New-RoundedIconBitmap -Src $src -Size 64 -CornerRatio 0.22
        $favBmp.Save($favPath, [System.Drawing.Imaging.ImageFormat]::Png)
        $favBmp.Dispose()
        Write-Host ("Generated Favicon: {0}" -f $favPath)

        # 3. Android multi-density launcher & round icons
        $resRoot = Join-Path $repoRoot "apps\android\app\src\main\res"
        $densities = [ordered]@{
            "mipmap-mdpi"    = 48
            "mipmap-hdpi"    = 72
            "mipmap-xhdpi"   = 96
            "mipmap-xxhdpi"  = 144
            "mipmap-xxxhdpi" = 192
        }
        foreach ($kv in $densities.GetEnumerator()) {
            $dir = Join-Path $resRoot $kv.Key
            $sz = $kv.Value
            $sqPath = Join-Path $dir "ic_launcher.png"
            $rdPath = Join-Path $dir "ic_launcher_round.png"
            Ensure-ParentDir $sqPath

            $sqBmp = New-RoundedIconBitmap -Src $src -Size $sz -CornerRatio 0.22
            $sqBmp.Save($sqPath, [System.Drawing.Imaging.ImageFormat]::Png)
            $sqBmp.Dispose()

            $rdBmp = New-RoundedIconBitmap -Src $src -Size $sz -CornerRatio 0.50
            $rdBmp.Save($rdPath, [System.Drawing.Imaging.ImageFormat]::Png)
            $rdBmp.Dispose()
        }
        Write-Host "Generated Android mipmap icons (mdpi..xxxhdpi)"

        # 4. Android TV 16:9 Banner (640x360)
        $bannerPath = Join-Path $resRoot "drawable-xhdpi\tv_banner.png"
        New-TvBanner -Src $src -OutPath $bannerPath
        Write-Host ("Generated Android TV banner: {0} ({1} bytes)" -f $bannerPath, (Get-Item $bannerPath).Length)
    } finally {
        $src.Dispose()
    }
}

if ($EmbedExe) {
    if (-not (Test-Path $EmbedExe)) {
        throw "Target EXE not found: $EmbedExe"
    }
    Embed-IcoIntoExe -ExePath $EmbedExe -IcoPath $icoPath
}
