# static-island 원격 저장소 계정 스위치
# 실행 예: .\switch-remote.ps1
# cjf8140 / costa-nico 중 선택해 origin URL을 바꿉니다.

param(
    [Parameter(Mandatory=$false)]
    [string]$Account
)

$repo = "cjf8140/static-island"  # 현재 레포 경로 (cjf8140 기준)

if (-not $Account) {
    Write-Host "어느 계정으로 원격을 돌릴까요?" -ForegroundColor Cyan
    Write-Host "  1) cjf8140"
    Write-Host "  2) costa-nico"
    $sel = Read-Host "번호 입력 (1 or 2)"
    $Account = if ($sel -eq "2") { "costa-nico" } else { "cjf8140" }
}

switch ($Account) {
    "cjf8140" {
        $url = "git@github-cjf8140:cjf8140/static-island.git"
        $acctLabel = "cjf8140"
    }
    "costa-nico" {
        # costa-nico 계정의 레포 경로는 실제 소유자에 맞게 수정하세요.
        $url = "git@github-costa-nico:costa-nico/static-island.git"
        $acctLabel = "costa-nico"
    }
    default {
        Write-Error "알 수 없는 계정: $Account (cjf8140 또는 costa-nico)"
        exit 1
    }
}

git remote set-url origin $url
Write-Host "origin 원격을 $acctLabel 계정으로 변경했습니다: $url" -ForegroundColor Green
git remote -v
