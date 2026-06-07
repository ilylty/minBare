$tcp = New-Object System.Net.Sockets.TcpClient
$tcp.Connect("127.0.0.1", 4444)
$ns = $tcp.GetStream()
$writer = New-Object System.IO.StreamWriter($ns)
$writer.AutoFlush = $true

Start-Sleep -Seconds 4

$commands = @(
    "ls",
    "write hello.txt Hello_FAT16",
    "cat hello.txt",
    "mkdir testdir",
    "ls",
    "cat testdir",
    "cd testdir",
    "write inner.txt inside_dir",
    "cat inner.txt",
    "ls",
    "cd ..",
    "ls testdir",
    "cat testdir",
    "rm hello.txt",
    "rmdir testdir",
    "ls",
    "poweroff"
)

foreach ($cmd in $commands) {
    $writer.WriteLine($cmd)
    Start-Sleep -Milliseconds 800
}

Start-Sleep -Seconds 2

$output = ""
while ($ns.DataAvailable) {
    $buf = New-Object byte[] 8192
    $n = $ns.Read($buf, 0, 8192)
    $output += [System.Text.Encoding]::ASCII.GetString($buf, 0, $n)
}

$tcp.Close()
Write-Host $output
