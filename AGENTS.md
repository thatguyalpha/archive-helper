# Archive Helper — Agent Guidelines & Conventions

These instructions apply to all AI coding agents working in this repository.

---

## 1. Performance & Benchmarking Guidelines
* **Performance Files Location**: Any files created to measure, profile, benchmark, or improve performance (including benchmark CLI runners, profiling scripts, measurement tools, benchmark result datasets, and visualization chart generators) **must be placed in the `.benchmark/` directory**.
* **Git Cleanliness**: The `.benchmark/` directory is ignored by Git in `.gitignore` to keep the production repository clean and free of transient test or benchmark artifacts.
