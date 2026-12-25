# F-003 hub.db not set to 0600 explicitly (defense in depth)

**Status: open in 1.2.2 (the service's UMask=0077 makes it 0600 on installed hubs; verified live); fixed on main for the next release** (`Db::open` sets 0600, test `the_catalog_is_private_whatever_the_umask`, run as root and as nobody).

- **Test:** VAULT-01 | **Severity:** Informational (not exploitable as configured)
The data directory is 0700 (`create_private_dir`) and a live `nobody` read
of hub.db was denied, so it is not exposed. But on a hand-started hub
(root umask 0002) hub.db itself is 0644; the code relies on the parent
dir / systemd `UMask=0077`. Recommend setting the SQLite file mode to
0600 explicitly after open, so a relaxed dir mode or a copied db cannot
leak password/token hashes and encrypted blobs.
