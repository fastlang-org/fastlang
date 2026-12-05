## Windows SmartScreen

Windows may display a SmartScreen warning for the installer, especially when it is unsigned or its publisher reputation is still being established. If you trust the downloaded file, select **More info** and then **Run anyway**.

## Checksums

Verify downloaded files against `SHA256SUMS.txt` with `sha256sum -c SHA256SUMS.txt` on Linux/macOS, or `Get-FileHash -Algorithm SHA256 <file>` in PowerShell.
