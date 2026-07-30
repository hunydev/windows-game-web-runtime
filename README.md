# Windows Game Web Runtime

사용자가 직접 선택한 로컬 Windows 게임 파일 또는 폴더를 브라우저 안에서 실행하기 위한 독립 호환 레이어입니다.

이 저장소와 배포물에는 게임 실행 파일, 리소스, 음원, 이미지, 로고, SoundFont를 포함하지 않습니다. 서버에는 그러한 파일을 받는 API가 없으며 브라우저는 로컬 `File` 객체를 메모리에서 직접 읽습니다. 파일을 구하는 방법이나 다운로드 위치도 안내하지 않습니다.

## 경계

- 필수 입력은 사용자가 파일 또는 폴더 선택기로 고르는 EXE, FLD, WLK, MLK 형식입니다.
- SF2는 선택 입력이며 선택하지 않으면 브라우저 기본 합성음을 사용합니다.
- 입력 바이트는 Worker를 포함한 현재 브라우저 실행 컨텍스트 안에서만 처리됩니다.
- 세이브와 자동 복구 데이터는 사용자의 브라우저 저장소에만 기록됩니다.
- 서버 업로드, 원격 변환, 원격 캐시, 화면 전송 기능은 없습니다.
- 기술적 보호조치 우회나 게임 판정·재화·캐릭터 상태 강제변경 기능은 제공하지 않습니다.

지원 상태는 [호환 목록](docs/COMPATIBILITY.md)에서 확인할 수 있습니다.

## 개발

```bash
cargo test --all-targets
cd web
npm ci
npm run verify:boundary
```

WASM 빌드 후 로컬 정적 서버를 실행합니다.

```powershell
.\scripts\build-wasm.ps1
.\scripts\dev-server.ps1
```

고정 포트의 원격 미리보기가 필요하면 읽기 전용 정적 서버의 전용 환경변수를 지정합니다.

```bash
RUNTIME_PREVIEW_HOST=0.0.0.0 RUNTIME_PREVIEW_PORT=8000 npm --prefix web run serve
```

정책과 구현 경계:

- [자산 정책](docs/ASSET_POLICY.md)
- [데이터 흐름](docs/ARCHITECTURE.md)
- [독자 구현 및 기여 출처 정책](docs/PROVENANCE.md)
