# 데이터 흐름

```text
사용자 파일·폴더 선택기
        │ File.arrayBuffer()
        ▼
브라우저 메인 스레드 ── structured clone ──▶ 브라우저 Worker/WASM
        │                                      │
        └─ 선택적 로컬 SF2 ─▶ Web Audio        └─ 화면/음원 이벤트

세이브·복구 상태 ─▶ 사용자 브라우저의 IndexedDB
```

게임 입력 경로에는 서버가 없습니다. 배포 서버는 HTML, JavaScript, WASM과 제3자 오디오 라이브러리만 정적 제공하며 POST, WebSocket, 업로드, 원격 변환 엔드포인트를 구현하지 않습니다.

Service Worker는 애플리케이션 코드만 캐시합니다. 사용자가 선택한 파일은 URL로 만들거나 `fetch`하지 않으므로 Service Worker와 HTTP 캐시를 통과하지 않습니다.
