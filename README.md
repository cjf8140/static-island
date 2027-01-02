# static-island

Windows용 macOS 노치 오버레이. Rust + Win32, 프레임워크 없음.

## 실행

```
cargo run --release
```

상시 실행본은 `%LOCALAPPDATA%\Programs\static-island\static-island.exe`에 복사해서 쓴다.
코드를 고치면 `cargo build --release` 후 그 exe를 같은 경로로 다시 복사한다.

상시 실행은 두 겹이다.
- `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` 값 `static-island`: 로그온 시 실행
- 예약 작업 `static-island-watchdog`: 로그온 직후 + 1분마다 `watchdog.vbs`를 실행.
  Run 값이 비어 있지 않고 exe가 존재하면 실행하므로, 앱이 종료/강제 종료돼도 1분 안에 다시 켜진다.
- 앱의 단일 인스턴스 뮤텍스 덕분에 이미 켜져 있으면 중복 실행은 즉시 끝난다.
- 진짜로 끄려면 트레이 메뉴에서 `시작 시 자동 실행`을 끈 뒤 `종료` (Run 값이 비면 watchdog도 건너뛴다).

## 구현 완료 (Phase 1 + 2 + 파일 바스켓)

- 모든 모니터 상단 중앙에 하나씩 필(pill) 배치, `HH:MM` 표시
- 모니터 추가/제거·해상도 변경 시 자동 재구성 (`WM_DISPLAYCHANGE`)
- 모니터별 DPI 독립 처리 (`WM_DPICHANGED`)
- 분이 바뀔 때만 리렌더 (유휴 갱신 0회)
- 접힘 상태: 1분마다 `HH:MM` (+ 배터리가 있는 기기에서만 잔량 표시. 데스크톱은 시간만)
- 마우스를 올리면 확장: 300px 넓은 패널에 초 단위 시계 + 날짜/요일 + 오픈코드 상태(우상단 라벨+점) + 시스템 통계 + 파일 임시 보관함
- 통계: `CPU`(`GetSystemTimes` 델타), `RAM`(`GlobalMemoryStatusEx`), `BAT`(`GetSystemPowerStatus`)
- 오픈코드 상태등: 서비스가 켜져 있을 때만 표시(유휴=초록, 작업중=노랑). 없으면 점 자체를 그리지 않음
- 확장 시 작업 중인 opencode 세션 제목을 세션당 한 줄씩 표시 (`/api/session/active` + `/api/session`). 줄 수만큼 패널이 늘어남
- 임시 보관함 행 높이 30px, 파일명 12px로 확대
- 파일 드롭: OLE `IDropTarget` / `RegisterDragDrop`. 끌어오는 동안 확장되고, 놓으면 경로만 보관 (중복 무시)
- 바스켓: 파일명 목록. 줄을 클릭하면 선택(하이라이트), 오른쪽 `×`는 그 항목만 제거
- 드래그: 선택된 줄을 끌면 선택 전체, 선택 안 된 줄은 그것만 `SHDoDragDrop`으로 이동·복사
- 이동 후 사라진 경로는 바스켓에서 자동 정리
- 목록은 화면 높이에 맞춰 표시하고, 넘치면 `+N개 더`로 접힘
- 드롭은 `DROPEFFECT_COPY`만 반환. 원본 파일은 이동·삭제하지 않음
- 빠른 기능: 펼친 상태의 `● 화면 가리기` 클릭 → 모든 모니터를 검게 덮음. 아무 키/마우스 클릭으로 해제
- 통계/바스켓 갱신은 **확장 상태에서만 1초**. 접히면 중단, 열 때 CPU 첫 1초는 `--`
- 벗어나면 축소
- 픽셀 알파 히트테스트: 투명 영역은 클릭 통과, 필 몸통만 입력 받음
- 트레이 아이콘 우클릭 → 바스켓 비우기 / 시작 시 자동 실행(체크) / 종료
- 자동 실행: 첫 실행 때 `HKCU\...\CurrentVersion\Run`에 현재 exe 경로를 등록, 이후 실행에서 경로가 바뀌었으면 갱신
- 최상위 유지: 생성 직후와 매 타이머(접힘 1분/확장 1초)마다 `SetWindowPos(HWND_TOPMOST)` 재적용. 로그온 때 최상위 비트가 무시돼 다른 창 뒤에 깔리는 문제 대응

구현: 레이어드 창(`UpdateLayeredWindow`) + 4x4 슈퍼샘플 래스터 + GDI 텍스트.
의존성: `windows`(Win32 FFI) 하나. 텍스트는 GDI(`Segoe UI`, 한글은 `Malgun Gothic`).
드롭 대상은 모니터마다 하나씩 `IDropTarget`을 등록하고, 창을 파괴할 때 `RevokeDragDrop` 한다.
드래그 아웃은 셸 `IShellItemArray`의 `BHID_DataObject`를 `SHDoDragDrop`에 넘겨 탐색기가 직접 처리하게 한다.

측정: 유휴 CPU 0ms. 2모니터 작업 집합 ~11MB (셸 드래그를 한 번 쓰면 ~29MB). fontdue로 한글 폰트를 파싱하면 +139MB라 GDI로 대체함.

## 다음 단계

4. 바스켓 스크롤/전체 선택 단축 (지금은 클릭 토글, 화면 높이 넘으면 `+N개 더`)
5. 클립보드: `AddClipboardFormatListener` (Win11 존중 플래그 필수)

## 알려진 단축

- 확장/축소 애니메이션 없음 (즉시 리사이즈)
- 설정 파일 없음. 자동 실행 상태만 레지스트리(`HKCU Run`, 값 `static-island`)에 저장
- 자동 실행 끄면 값이 빈 문자열이 됨. 수동 실행해도 다시 켜지지 않고, 트레이 메뉴로만 켜짐
- 시스템 통계는 전체 CPU/RAM 퍼센트만. 코어별, 디스크, 네트워크 없음
- 배터리는 잔량 퍼센트 + 충전 중이면 `+`. 충전 속도/남은 시간 없음
- 바스켓은 경로만 보관: 앱을 끄면 사라지고, 원본 이동·삭제 없음
- 선택은 클릭 토글만. Ctrl/Shift 다중 선택, 전체 선택 없음
- 목록 스크롤 없음. 화면 높이를 넘는 항목은 `+N개 더`로 숨고 개별 조작 불가(전체 비우기만)
- 드래그 아웃 중 이동/복사 구분은 대상이 결정. 순서 변경 없음
- 호버만으로 확장. 클릭 고정(pin) 동작 없음
