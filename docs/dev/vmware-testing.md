# Testing the VMware code

## Unit tests

`cargo test -p mb-agent vmware` covers the tar stream (also read back by GNU
tar), `.vmx` and descriptor parsing and rewriting, `vim-cmd` and `esxcli`
output, SOAP answers and faults.

## vSphere API against vcsim

[vcsim](https://github.com/vmware/govmomi/tree/main/vcsim) is VMware's own
simulator of the vSphere API (Apache-2.0). It is a test tool only; it is
not shipped. It is a separate Go module inside govmomi, so build it from a
tag (Go from Debian: `apt install golang-go`):

```sh
git clone --depth 1 --branch v0.52.0 https://github.com/vmware/govmomi.git
(cd govmomi/vcsim && go build -o /var/tmp/vcsim .)
(cd govmomi/govc && go build -o /var/tmp/govc .)
```

vcsim keeps empty VM files. Give one VM real ones (a `.vmx` with a disk, a
descriptor, a few MiB of data and an NVRAM), power it off, and run the test:

```sh
/var/tmp/vcsim -l 127.0.0.1:18989 -esx &      # without -esx: vCenter
export GOVC_URL=https://user:pass@127.0.0.1:18989/sdk GOVC_INSECURE=1
VM=ha-host_VM1                                 # vCenter: e.g. DC0_C0_RP0_VM0
govc vm.power -off $VM
# upload <VM>/<VM>.vmx, <VM>/disk1.vmdk, <VM>/disk1-flat.vmdk, <VM>/<VM>.nvram
#   with: govc datastore.upload -ds LocalDS_0 <local file> <VM>/<name>
MB_TEST_VCSIM=https://127.0.0.1:18989 MB_TEST_VCSIM_VM=$VM \
  cargo test -p mb-agent vcsim
```

The `.vmx` needs `scsi0:0.fileName = "disk1.vmdk"` and
`nvram = "<VM>.nvram"`; the descriptor `createType="vmfs"` and an extent
line `RW 8192 VMFS "disk1-flat.vmdk"`. Without `MB_TEST_VCSIM` the test
does nothing.

vcsim does not make delta disks for snapshots, so the snapshot chain, and
the SSH path (`vim-cmd`, `esxcli`), need a real ESXi host (a nested ESXi 8
VM is enough).
