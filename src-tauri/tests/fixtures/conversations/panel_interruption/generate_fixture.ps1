param([switch]$VerifyOnly, [string]$OutputDirectory)

$ErrorActionPreference = "Stop"
$fixture = $PSScriptRoot
$manifest = Get-Content -LiteralPath (Join-Path $fixture "manifest.json") -Raw | ConvertFrom-Json

function Get-Sha256([string]$Path) {
    (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

if ($VerifyOnly) {
    foreach ($speaker in $manifest.speakers) {
        $path = Join-Path $fixture $speaker.input
        if ((Get-Sha256 $path) -ne $speaker.sha256) { throw "Hash mismatch: $($speaker.input)" }
    }
    Write-Output "Verified $($manifest.speakers.Count) fixture WAV hashes."
    exit 0
}

if ([string]::IsNullOrWhiteSpace($OutputDirectory)) {
    throw "Pass -OutputDirectory for candidate WAVs, or -VerifyOnly."
}

$candidate = [IO.Path]::GetFullPath($OutputDirectory)
$canonical = [IO.Path]::GetFullPath($fixture)
if ($candidate.TrimEnd('\') -eq $canonical.TrimEnd('\')) {
    throw "Refusing to overwrite the canonical fixture directory."
}
New-Item -ItemType Directory -Path $candidate -Force | Out-Null

$provenance = Get-Content -LiteralPath (Join-Path $fixture "provenance.json") -Raw | ConvertFrom-Json
Add-Type -AssemblyName System.Speech
$temporary = Join-Path ([IO.Path]::GetTempPath()) ("sb-vad-fixture-" + [Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $temporary | Out-Null
try {
    foreach ($speaker in $manifest.speakers) {
        $events = @($manifest.events | Where-Object speaker -eq $speaker.id)
        $inputs = [Collections.Generic.List[string]]::new()
        $filters = [Collections.Generic.List[string]]::new()
        for ($index = 0; $index -lt $events.Count; $index++) {
            $event = $events[$index]
            $clip = Join-Path $temporary ("$($speaker.id)-$index.wav")
            $synth = [System.Speech.Synthesis.SpeechSynthesizer]::new()
            try {
                $synth.SelectVoice($provenance.synthesis.voices.$($speaker.id))
                $synth.Rate = $provenance.synthesis.rate
                $synth.Volume = $provenance.synthesis.volume
                $synth.SetOutputToWaveFile($clip)
                $synth.Speak($event.text)
            } finally { $synth.Dispose() }
            $inputs.Add("-i"); $inputs.Add($clip)
            $duration = ($event.endMs - $event.startMs) / 1000.0
            $filters.Add("[$index`:a]aresample=16000,aformat=sample_fmts=s16:channel_layouts=mono,atrim=duration=$duration,adelay=$($event.startMs)|$($event.startMs)[c$index]")
        }
        $labels = (0..($events.Count - 1) | ForEach-Object { "[c$_]" }) -join ""
        $filters.Add("${labels}amix=inputs=$($events.Count):duration=longest:normalize=0,apad,atrim=duration=$($manifest.durationMs / 1000.0)[out]")
        $output = Join-Path $candidate $speaker.input
        & ffmpeg -hide_banner -loglevel error -y @inputs -filter_complex ($filters -join ";") -map "[out]" -ar 16000 -ac 1 -c:a pcm_s16le $output
        if ($LASTEXITCODE -ne 0) { throw "ffmpeg failed for $($speaker.id)" }
        Write-Output "$($speaker.input) $(Get-Sha256 $output)"
    }
} finally {
    $resolvedTemporary = [IO.Path]::GetFullPath($temporary)
    $systemTemporary = [IO.Path]::GetFullPath([IO.Path]::GetTempPath())
    if ($resolvedTemporary.StartsWith($systemTemporary, [StringComparison]::OrdinalIgnoreCase)) {
        Remove-Item -LiteralPath $resolvedTemporary -Recurse -Force
    }
}
