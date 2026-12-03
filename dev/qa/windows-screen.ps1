# Screen service for dev/qa/windows_training.py: one JSON request per input line, one JSON
# reply per output line. It captures the primary screen, reads it with Windows OCR, and
# sends real mouse clicks, so the Desktop is driven the way a person drives it.
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName System.Drawing
Add-Type -AssemblyName System.Runtime.WindowsRuntime
$null = [Windows.Storage.StorageFile,Windows.Storage,ContentType=WindowsRuntime]
$null = [Windows.Storage.Streams.IRandomAccessStream,Windows.Storage.Streams,ContentType=WindowsRuntime]
$null = [Windows.Graphics.Imaging.BitmapDecoder,Windows.Graphics.Imaging,ContentType=WindowsRuntime]
$null = [Windows.Graphics.Imaging.SoftwareBitmap,Windows.Graphics.Imaging,ContentType=WindowsRuntime]
$null = [Windows.Media.Ocr.OcrEngine,Windows.Foundation,ContentType=WindowsRuntime]
$null = [Windows.Media.Ocr.OcrResult,Windows.Foundation,ContentType=WindowsRuntime]
Add-Type @'
using System;
using System.Runtime.InteropServices;
public static class QaScreen {
    [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr window);
    [DllImport("user32.dll")] public static extern bool ShowWindowAsync(IntPtr window, int mode);
    [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
    [DllImport("user32.dll")] public static extern void mouse_event(uint flags, int x, int y, int data, UIntPtr extra);
}
'@
[void][QaScreen]::SetProcessDPIAware()
$asTask = [System.WindowsRuntimeSystemExtensions].GetMethods() | Where-Object {
    $_.Name -eq 'AsTask' -and $_.IsGenericMethod -and $_.GetParameters().Count -eq 1 -and $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncOperation`1'
} | Select-Object -First 1
$ocr = [Windows.Media.Ocr.OcrEngine]::TryCreateFromUserProfileLanguages()
if (-not $ocr) { throw 'Windows OCR has no language available' }
# Small interface text reads better enlarged.
$zoom = 2

function Complete-Async($Operation, [Type]$ResultType) {
    $task = $asTask.MakeGenericMethod($ResultType).Invoke($null, @($Operation))
    $task.Wait()
    $task.Result
}

function Read-Text([string]$File) {
    $item = Complete-Async ([Windows.Storage.StorageFile]::GetFileFromPathAsync($File)) ([Windows.Storage.StorageFile])
    $stream = Complete-Async ($item.OpenAsync([Windows.Storage.FileAccessMode]::Read)) ([Windows.Storage.Streams.IRandomAccessStream])
    try {
        $decoder = Complete-Async ([Windows.Graphics.Imaging.BitmapDecoder]::CreateAsync($stream)) ([Windows.Graphics.Imaging.BitmapDecoder])
        $bitmap = Complete-Async ($decoder.GetSoftwareBitmapAsync()) ([Windows.Graphics.Imaging.SoftwareBitmap])
        try { Complete-Async ($ocr.RecognizeAsync($bitmap)) ([Windows.Media.Ocr.OcrResult]) }
        finally { $bitmap.Dispose() }
    } finally { $stream.Dispose() }
}

# The screen as a PNG at FILE, and its words (`l`: their line) with their places in screen pixels.
function Get-Frame([string]$File) {
    $File = [IO.Path]::GetFullPath($File)
    $bounds = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
    $shot = [System.Drawing.Bitmap]::new($bounds.Width, $bounds.Height)
    $large = [System.Drawing.Bitmap]::new($bounds.Width * $zoom, $bounds.Height * $zoom)
    $temp = [IO.Path]::ChangeExtension($File, '.ocr.png')
    try {
        $g = [System.Drawing.Graphics]::FromImage($shot)
        try { $g.CopyFromScreen($bounds.Location, [System.Drawing.Point]::Empty, $bounds.Size) }
        finally { $g.Dispose() }
        $shot.Save($File, [System.Drawing.Imaging.ImageFormat]::Png)
        $g = [System.Drawing.Graphics]::FromImage($large)
        try {
            $g.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
            $g.DrawImage($shot, 0, 0, $large.Width, $large.Height)
        } finally { $g.Dispose() }
        $large.Save($temp, [System.Drawing.Imaging.ImageFormat]::Png)
    } finally { $shot.Dispose(); $large.Dispose() }
    try { $result = Read-Text $temp } finally { Remove-Item $temp -ErrorAction SilentlyContinue }
    $words = [System.Collections.Generic.List[object]]::new()
    $row = 0
    foreach ($line in $result.Lines) {
        foreach ($word in $line.Words) {
            $r = $word.BoundingRect
            $words.Add(@{ t = $word.Text; l = $row; x = [int]($r.X / $zoom); y = [int]($r.Y / $zoom); w = [int]($r.Width / $zoom); h = [int]($r.Height / $zoom) })
        }
        $row++
    }
    @{ ok = $true; width = $bounds.Width; height = $bounds.Height; words = $words.ToArray() }
}

function Send-Click([int]$X, [int]$Y) {
    [void][QaScreen]::SetCursorPos($X - 3, $Y)
    Start-Sleep -Milliseconds 80
    [void][QaScreen]::SetCursorPos($X, $Y)
    # A relative move of nothing still tells the window where the pointer is.
    [QaScreen]::mouse_event(1, 0, 0, 0, [UIntPtr]::Zero)
    Start-Sleep -Milliseconds 220
    [QaScreen]::mouse_event(2, 0, 0, 0, [UIntPtr]::Zero)
    Start-Sleep -Milliseconds 70
    [QaScreen]::mouse_event(4, 0, 0, 0, [UIntPtr]::Zero)
    @{ ok = $true }
}

# The pointer away from the window's content, so no row is hovered and no tooltip shows.
function Move-Pointer([int]$X, [int]$Y) {
    [void][QaScreen]::SetCursorPos($X, $Y)
    [QaScreen]::mouse_event(1, 0, 0, 0, [UIntPtr]::Zero)
    @{ ok = $true }
}

# The Desktop window of process ID, maximized and in front.
function Show-Window([int]$Id) {
    $process = Get-Process -Id $Id -ErrorAction Stop
    $process.Refresh()
    if ($process.MainWindowHandle -eq [IntPtr]::Zero) { return @{ ok = $false; error = 'The process has no window' } }
    [void][QaScreen]::ShowWindowAsync($process.MainWindowHandle, 3)
    [void][QaScreen]::SetForegroundWindow($process.MainWindowHandle)
    @{ ok = $true; title = $process.MainWindowTitle }
}

while ($null -ne ($line = [Console]::In.ReadLine())) {
    if (-not $line.Trim()) { continue }
    try {
        $request = $line | ConvertFrom-Json
        $reply = switch ($request.do) {
            'frame' { Get-Frame $request.file }
            'click' { Send-Click $request.x $request.y }
            'move' { Move-Pointer $request.x $request.y }
            'show' { Show-Window $request.pid }
            'quit' { @{ ok = $true } }
            default { @{ ok = $false; error = "Unknown request $($request.do)" } }
        }
    } catch {
        $reply = @{ ok = $false; error = "$_" }
    }
    [Console]::Out.WriteLine(($reply | ConvertTo-Json -Compress -Depth 6))
    [Console]::Out.Flush()
    if ($request.do -eq 'quit') { break }
}
