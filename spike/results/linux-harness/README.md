# Linux harness results (NOT Windows measurements)

The cloud container that built the Phase 0 spike produced these files. It had no Windows PC, no GPU and no Apple account.

- `ui-*`: the Slint UI spike under Xvfb at 60 Hz with glibc malloc. The femtovg run used Mesa llvmpipe (OpenGL on the CPU).
- `api-mock.*`: the API spike against `spike/api/test/mock_api.py`, a local stand-in server. Every "works" in it is about the probe code, **not** about Apple's API.

`PERF.md` summarizes them in "Linux test harness". The Windows run writes its own files one level up, in `spike/results/`. The report step reads only that level, so these files never mix into it.
