# F-004 Hub service runs as root

**Status: mitigated (2026-11-14) by ADR-012; see F-006.**

- **Test:** HOST-01 | **Severity:** Informational

The hub still runs as root, because backups read and restores write files
of every owner. Since 2026-11-14 it does so without mount rights, without
raw disk access and without device nodes: the small helper `mb-diskd` does
the disk work and checks every request. `systemd-analyze security mb-hub`
went from 8.3 EXPOSED to 3.2 OK, and each remaining item is justified in
F-006.

**Correction:** the first version of this finding said the dangerous
capabilities (`CAP_SYS_MODULE`, …) were dropped. That was a misreading;
the unit listed none. The live HOST-02 re-test found it (F-006).
