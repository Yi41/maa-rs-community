# maa-core tests

- `core_flow.rs`: M1-A2 offline acceptance with injected `MockController` + fixture resource.
  Covers connect/disconnect/screenshot, task queue CRUD + D1/D2 guards, full chain trace/frame/event/log,
  failure trace self-containment, action failure, DeviceError mapping, pause/resume/stop timing,
  and OCR detection when vendor OCR assets exist.
  Run: `cargo test -p maa-core --test core_flow -- --nocapture`
  (Linux also needs `ORT_LIB_LOCATION`/`ORT_PREFER_DYNAMIC_LINK=1`/`LD_LIBRARY_PATH`; Windows static by default.)
