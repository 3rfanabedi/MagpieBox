# Assessment scope (copy to `scope.local.md`; that file is git-ignored)

Fill in real values. Nothing outside this file may be tested.

| Name | Role | Address | Access the assessor has | May be attacked destructively? |
|---|---|---|---|---|
| LAB | host for assessment machines | `<address>` | root (SSH key `<path>`) | no (only its assessment guests) |
| ATTACK | Kali machine (to be created) | `<address>` | root | yes, it is ours |
| HUB-T | throwaway hub (to be created) | `<address>:8443`, agents `:8444` | root, admin | **yes** |
| HUB-T2 | second throwaway hub (to be created) | `<address>` | root, admin | **yes** |
| AGENT-L | Linux agent machine (to be created) | `<address>` | root | **yes** |
| AGENT-W | Windows agent machine | `<address>` | Administrator | yes, the agent only |
| HUB-P | the working hub | `<address>:<port>` | root on its host, an admin API token at `<path>` | **no**: read-only and non-destructive tests |
| BACKUP | the backup server / storage of HUB-P | `<address or path>` | read access to repositories | **no**: read only |
| PUBLIC | public name of HUB-P, if any | `<https://name>` | none | no: application-level, gentle rate |

Protected disks (never touch): `<serial>`, `<serial>`
Erasable disk for tests, if any: `<serial>` on `<machine>`
Release under test: commit `<sha>`, tarball SHA-256 `<sum>`
Where secrets for the assessment live (never printed): `<paths>`
