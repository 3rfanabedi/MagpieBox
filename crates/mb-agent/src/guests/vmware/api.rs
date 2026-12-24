//! The vSphere API (SOAP, `/sdk`) of an ESXi host or vCenter, with the
//! certificate pinned like an XCP-ng pool's. Files go through the
//! datastore's HTTP interface (`/folder`) in the same session.
//!
//! Only the calls MagpieBox needs, written by hand: a property collector
//! read, snapshot and power tasks, the file manager, and registration.

use std::{collections::HashMap, sync::Arc, time::Duration};

use mb_proto::guest::Remote;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use zeroize::Zeroizing;

use super::{
    Item, LIMIT, Power, Reach, SHUTDOWN_SECONDS, SLOW_LIMIT, Snap, Store, Vm, files::DsPath, tar,
};
use crate::guests::xcpng::{base_url, client, error_chain};

const SOAP_ACTION: &str = "urn:vim25/6.5";
/// Answers are small; a large inventory is paged.
const ANSWER_MAX: usize = 32 << 20;
const LICENCE_HINT: &str = "this host's licence does not allow changes through the vSphere API (the free ESXi licence); connect over SSH instead";

/// An XML element, owned.
#[derive(Debug, Clone, Default)]
pub struct X {
    pub tag: String,
    /// `type` or `xsi:type`.
    pub ty: String,
    pub text: String,
    pub kids: Vec<X>,
}

impl X {
    fn get(&self, tag: &str) -> Option<&X> {
        self.kids.iter().find(|k| k.tag == tag)
    }

    fn all<'a>(&'a self, tag: &'a str) -> impl Iterator<Item = &'a X> {
        self.kids.iter().filter(move |k| k.tag == tag)
    }

    fn text_of(&self, tag: &str) -> &str {
        self.get(tag).map_or("", |k| k.text.as_str())
    }

    /// The first element `tag` anywhere below.
    #[cfg(test)]
    fn find(&self, tag: &str) -> Option<&X> {
        self.kids
            .iter()
            .find_map(|k| if k.tag == tag { Some(k) } else { k.find(tag) })
    }

    fn mo(&self) -> Mo {
        Mo {
            ty: self.ty.clone(),
            val: self.text.clone(),
        }
    }
}

fn own(n: roxmltree::Node<'_, '_>) -> X {
    let ty = n
        .attributes()
        .find(|a| a.name() == "type")
        .map(|a| a.value().to_string())
        .unwrap_or_default();
    let mut x = X {
        tag: n.tag_name().name().to_string(),
        ty,
        ..X::default()
    };
    for c in n.children() {
        if c.is_element() {
            x.kids.push(own(c));
        } else if c.is_text() {
            x.text.push_str(c.text().unwrap_or(""));
        }
    }
    x.text = x.text.trim().to_string();
    x
}

/// The body's answer element, or the fault as an error.
fn parse(xml: &str) -> Result<X, String> {
    let doc = roxmltree::Document::parse(xml).map_err(|e| format!("unreadable answer: {e}"))?;
    let body = doc
        .descendants()
        .find(|n| n.tag_name().name() == "Body")
        .ok_or("the answer has no SOAP body")?;
    let first = body
        .children()
        .find(roxmltree::Node::is_element)
        .ok_or("empty SOAP answer")?;
    let x = own(first);
    if x.tag == "Fault" {
        let msg = x.text_of("faultstring").to_string();
        let kind = x
            .get("detail")
            .and_then(|d| d.kids.first())
            .map(|f| f.tag.trim_end_matches("Fault").to_string())
            .unwrap_or_default();
        return Err(fault(&kind, &msg));
    }
    Ok(x)
}

fn fault(kind: &str, msg: &str) -> String {
    if msg.contains("license") && msg.contains("prohibits") || kind == "RestrictedVersion" {
        return LICENCE_HINT.into();
    }
    match kind {
        "InvalidLogin" => "the host refused the user name or password".into(),
        "NoPermission" => format!("the account may not do this ({msg})"),
        _ if msg.is_empty() => format!("vSphere fault {kind}"),
        _ => msg.to_string(),
    }
}

fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&apos;"),
            c => o.push(c),
        }
    }
    o
}

/// A managed object reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mo {
    ty: String,
    val: String,
}

impl Mo {
    fn new(ty: &str, val: &str) -> Mo {
        Mo {
            ty: ty.into(),
            val: val.into(),
        }
    }

    fn xml(&self, tag: &str) -> String {
        format!(
            "<{tag} type=\"{}\">{}</{tag}>",
            esc(&self.ty),
            esc(&self.val)
        )
    }
}

/// One object of a property read.
struct Obj {
    mo: Mo,
    props: Vec<(String, X)>,
}

impl Obj {
    fn get(&self, name: &str) -> Option<&X> {
        self.props.iter().find(|(n, _)| n == name).map(|(_, v)| v)
    }

    fn text(&self, name: &str) -> &str {
        self.get(name).map_or("", |v| v.text.as_str())
    }
}

struct Dc {
    /// Its inventory path, for `/folder?dcPath=`.
    name: String,
    mo: Mo,
    vm_folder: Mo,
}

struct ApiStore {
    name: String,
    volume: String,
    free: u64,
    dc: usize,
    hosts: Vec<Mo>,
}

pub struct Api {
    http: reqwest::Client,
    url: String,
    pin: String,
    cookie: Zeroizing<String>,
    pc: Mo,
    views: Mo,
    sessions: Mo,
    file_manager: Mo,
    disk_manager: Mo,
    root: Mo,
    dcs: Vec<Dc>,
    stores: Vec<ApiStore>,
}

/// Percent-encoding for a URL path (`/` kept) or query value.
fn enc(s: &str, keep_slash: bool) -> String {
    let mut o = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) || (keep_slash && b == b'/') {
            o.push(char::from(b));
        } else {
            o.push_str(&format!("%{b:02X}"));
        }
    }
    o
}

fn envelope(body: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
         <soapenv:Envelope xmlns:soapenv=\"http://schemas.xmlsoap.org/soap/envelope/\" \
         xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\" xmlns=\"urn:vim25\">\
         <soapenv:Body>{body}</soapenv:Body></soapenv:Envelope>"
    )
}

async fn post(
    http: &reqwest::Client,
    url: &str,
    cookie: &str,
    body: &str,
    limit: Duration,
) -> Result<(X, Option<String>), String> {
    let mut req = http
        .post(format!("{url}/sdk"))
        .header("Content-Type", "text/xml; charset=utf-8")
        .header("SOAPAction", SOAP_ACTION)
        .body(envelope(body))
        .timeout(limit);
    if !cookie.is_empty() {
        req = req.header("Cookie", cookie);
    }
    let resp = req
        .send()
        .await
        .map_err(|e| format!("vSphere API {url}: {}", error_chain(&e)))?;
    let set = resp
        .headers()
        .get_all("set-cookie")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find(|v| v.starts_with("vmware_soap_session="))
        .and_then(|v| v.split(';').next())
        .map(str::to_string);
    if resp.content_length().is_some_and(|n| n > ANSWER_MAX as u64) {
        return Err("the vSphere answer is too large".into());
    }
    let text = resp
        .text()
        .await
        .map_err(|e| format!("vSphere API: {}", error_chain(&e)))?;
    if text.len() > ANSWER_MAX {
        return Err("the vSphere answer is too large".into());
    }
    Ok((parse(&text)?, set))
}

impl Api {
    pub async fn login(r: &Remote) -> Result<Api, String> {
        let url = base_url(&r.url)?;
        let http = client(Some(&r.fingerprint), Arc::default())?;
        let (sc, _) = post(
            &http,
            &url,
            "",
            "<RetrieveServiceContent><_this type=\"ServiceInstance\">ServiceInstance</_this></RetrieveServiceContent>",
            LIMIT,
        )
        .await?;
        let sc = sc.get("returnval").ok_or("no service content")?.clone();
        let mo = |t: &str| sc.get(t).map(X::mo).ok_or(format!("the API has no {t}"));
        let sessions = mo("sessionManager")?;
        let (_, cookie) = post(
            &http,
            &url,
            "",
            &format!(
                "<Login>{}<userName>{}</userName><password>{}</password></Login>",
                sessions.xml("_this"),
                esc(&r.username),
                esc(&r.password)
            ),
            LIMIT,
        )
        .await?;
        let mut api = Api {
            http,
            url,
            pin: r.fingerprint.clone(),
            cookie: Zeroizing::new(cookie.ok_or("the host gave no session")?),
            pc: mo("propertyCollector")?,
            views: mo("viewManager")?,
            sessions,
            file_manager: mo("fileManager")?,
            disk_manager: mo("virtualDiskManager")?,
            root: mo("rootFolder")?,
            dcs: Vec::new(),
            stores: Vec::new(),
        };
        if let Err(e) = api.load_stores().await {
            api.logout().await;
            return Err(e);
        }
        Ok(api)
    }

    async fn call(&self, body: &str, limit: Duration) -> Result<X, String> {
        Ok(post(&self.http, &self.url, &self.cookie, body, limit)
            .await?
            .0)
    }

    pub async fn logout(self) {
        let _ = self
            .call(
                &format!("<Logout>{}</Logout>", self.sessions.xml("_this")),
                LIMIT,
            )
            .await;
    }

    /// Properties of every object of `ty` (through a container view of
    /// the whole inventory) or of one object.
    async fn props(&self, ty: &str, paths: &[&str], one: Option<&Mo>) -> Result<Vec<Obj>, String> {
        let view = match one {
            Some(_) => None,
            None => {
                let v = self
                    .call(
                        &format!(
                            "<CreateContainerView>{}{}<type>{ty}</type><recursive>true</recursive></CreateContainerView>",
                            self.views.xml("_this"),
                            self.root.xml("container")
                        ),
                        LIMIT,
                    )
                    .await?;
                Some(v.get("returnval").ok_or("no view")?.mo())
            }
        };
        let objects = match (&view, one) {
            (Some(v), _) => format!(
                "<objectSet>{}<skip>true</skip><selectSet xsi:type=\"TraversalSpec\"><name>v</name><type>ContainerView</type><path>view</path><skip>false</skip></selectSet></objectSet>",
                v.xml("obj")
            ),
            (None, Some(o)) => format!("<objectSet>{}<skip>false</skip></objectSet>", o.xml("obj")),
            (None, None) => unreachable!(),
        };
        let mut set = format!("<propSet><type>{ty}</type>");
        for p in paths {
            set.push_str(&format!("<pathSet>{p}</pathSet>"));
        }
        set.push_str("</propSet>");
        let mut out = Vec::new();
        let mut r = self
            .call(
                &format!(
                    "<RetrievePropertiesEx>{}<specSet>{set}{objects}</specSet><options><maxObjects>500</maxObjects></options></RetrievePropertiesEx>",
                    self.pc.xml("_this")
                ),
                LIMIT,
            )
            .await;
        loop {
            let x = match r {
                Ok(x) => x,
                Err(e) => {
                    self.drop_view(view.as_ref()).await;
                    return Err(e);
                }
            };
            let Some(rv) = x.get("returnval") else {
                break;
            };
            for o in rv.all("objects") {
                let Some(mo) = o.get("obj").map(X::mo) else {
                    continue;
                };
                let props = o
                    .all("propSet")
                    .filter_map(|p| Some((p.text_of("name").to_string(), p.get("val")?.clone())))
                    .collect();
                out.push(Obj { mo, props });
            }
            let token = rv.text_of("token").to_string();
            if token.is_empty() {
                break;
            }
            r = self
                .call(
                    &format!(
                        "<ContinueRetrievePropertiesEx>{}<token>{}</token></ContinueRetrievePropertiesEx>",
                        self.pc.xml("_this"),
                        esc(&token)
                    ),
                    LIMIT,
                )
                .await;
        }
        self.drop_view(view.as_ref()).await;
        Ok(out)
    }

    async fn drop_view(&self, v: Option<&Mo>) {
        if let Some(v) = v {
            let _ = self
                .call(
                    &format!("<DestroyView>{}</DestroyView>", v.xml("_this")),
                    LIMIT,
                )
                .await;
        }
    }

    async fn load_stores(&mut self) -> Result<(), String> {
        let dcs = self
            .props("Datacenter", &["name", "vmFolder", "datastore"], None)
            .await?;
        let stores = self
            .props(
                "Datastore",
                &[
                    "summary.name",
                    "summary.url",
                    "summary.freeSpace",
                    "summary.accessible",
                    "host",
                ],
                None,
            )
            .await?;
        for (i, d) in dcs.iter().enumerate() {
            let Some(vm_folder) = d.get("vmFolder").map(X::mo) else {
                continue;
            };
            self.dcs.push(Dc {
                name: d.text("name").to_string(),
                mo: d.mo.clone(),
                vm_folder,
            });
            let members: Vec<Mo> = d
                .get("datastore")
                .map(|v| v.kids.iter().map(X::mo).collect())
                .unwrap_or_default();
            for s in &stores {
                if !members.contains(&s.mo) || s.text("summary.accessible") != "true" {
                    continue;
                }
                let volume = s
                    .text("summary.url")
                    .trim_end_matches('/')
                    .rsplit('/')
                    .next()
                    .unwrap_or("")
                    .to_string();
                let hosts = s
                    .get("host")
                    .map(|h| {
                        h.kids
                            .iter()
                            .filter_map(|m| m.get("key"))
                            .map(X::mo)
                            .collect()
                    })
                    .unwrap_or_default();
                self.stores.push(ApiStore {
                    name: s.text("summary.name").to_string(),
                    volume,
                    free: s.text("summary.freeSpace").parse().unwrap_or(0),
                    dc: i.min(self.dcs.len() - 1),
                    hosts,
                });
            }
        }
        Ok(())
    }

    pub fn stores(&self) -> Vec<Store> {
        self.stores
            .iter()
            .map(|s| Store {
                name: s.name.clone(),
                volume: s.volume.clone(),
                free: s.free,
            })
            .collect()
    }

    fn store(&self, ds: &str) -> Result<&ApiStore, String> {
        self.stores
            .iter()
            .find(|s| s.name == ds)
            .ok_or_else(|| format!("datastore {ds} is not available"))
    }

    const VM_PROPS: &'static [&'static str] = &[
        "name",
        "config.instanceUuid",
        "config.uuid",
        "config.files.vmPathName",
        "config.hardware.memoryMB",
        "config.template",
        "runtime.powerState",
        "guest.toolsRunningStatus",
        "summary.storage.committed",
    ];

    fn vm_of(o: &Obj) -> Option<Vm> {
        if o.text("config.template") == "true" {
            return None;
        }
        let id = match o.text("config.instanceUuid") {
            "" => o.text("config.uuid"),
            i => i,
        };
        let vmx = DsPath::parse(o.text("config.files.vmPathName")).ok()?;
        if id.is_empty() {
            return None;
        }
        Some(Vm {
            handle: o.mo.val.clone(),
            id: id.to_string(),
            name: o.text("name").to_string(),
            power: match o.text("runtime.powerState") {
                "poweredOn" => Power::On,
                "suspended" => Power::Suspended,
                _ => Power::Off,
            },
            memory_mb: o.text("config.hardware.memoryMB").parse().unwrap_or(0),
            committed: o.text("summary.storage.committed").parse().unwrap_or(0),
            vmx,
            tools: o.text("guest.toolsRunningStatus") == "guestToolsRunning",
        })
    }

    pub async fn list(&self) -> Result<Vec<Vm>, String> {
        Ok(self
            .props("VirtualMachine", Self::VM_PROPS, None)
            .await?
            .iter()
            .filter_map(Self::vm_of)
            .collect())
    }

    fn vm_mo(vm: &Vm) -> Mo {
        Mo::new("VirtualMachine", &vm.handle)
    }

    /// Run a task and wait for it; its result.
    async fn task(&self, body: &str, limit: Duration) -> Result<X, String> {
        let r = self.call(body, LIMIT).await?;
        let task = r.get("returnval").ok_or("no task")?.mo();
        let start = std::time::Instant::now();
        let mut pause = Duration::from_millis(300);
        loop {
            let o = self
                .props(
                    "Task",
                    &["info.state", "info.error", "info.result"],
                    Some(&task),
                )
                .await?;
            let o = o.first().ok_or("the task vanished")?;
            match o.text("info.state") {
                "success" => return Ok(o.get("info.result").cloned().unwrap_or_default()),
                "error" => {
                    let e = o.get("info.error");
                    let msg = e.map_or("", |e| e.text_of("localizedMessage"));
                    let kind = e.and_then(|e| e.get("fault")).map_or("", |f| f.ty.as_str());
                    return Err(fault(kind, msg));
                }
                _ => {}
            }
            if start.elapsed() > limit {
                return Err(format!(
                    "the task did not finish within {} s",
                    limit.as_secs()
                ));
            }
            tokio::time::sleep(pause).await;
            pause = (pause * 2).min(Duration::from_secs(3));
        }
    }

    pub async fn snapshots(&self, vm: &Vm) -> Result<Vec<Snap>, String> {
        let o = self
            .props("VirtualMachine", &["snapshot"], Some(&Self::vm_mo(vm)))
            .await?;
        let mut out = Vec::new();
        if let Some(info) = o.first().and_then(|o| o.get("snapshot")) {
            walk_snapshots(info, &mut out);
        }
        Ok(out)
    }

    pub async fn snapshot(&self, vm: &Vm, name: &str, quiesce: bool) -> Result<Snap, String> {
        let r = self
            .task(
                &format!(
                    "<CreateSnapshot_Task>{}<name>{}</name><description>MagpieBox backup; removed when it ends</description><memory>false</memory><quiesce>{quiesce}</quiesce></CreateSnapshot_Task>",
                    Self::vm_mo(vm).xml("_this"),
                    esc(name)
                ),
                SLOW_LIMIT,
            )
            .await?;
        Ok(Snap {
            name: name.to_string(),
            handle: r.text,
        })
    }

    pub async fn remove_snapshot(&self, s: &Snap) -> Result<(), String> {
        self.task(
            &format!(
                "<RemoveSnapshot_Task>{}<removeChildren>false</removeChildren><consolidate>true</consolidate></RemoveSnapshot_Task>",
                Mo::new("VirtualMachineSnapshot", &s.handle).xml("_this")
            ),
            SLOW_LIMIT,
        )
        .await
        .map(drop)
    }

    pub async fn shutdown(&self, vm: &Vm) -> Result<(), String> {
        let mo = Self::vm_mo(vm);
        self.call(
            &format!("<ShutdownGuest>{}</ShutdownGuest>", mo.xml("_this")),
            LIMIT,
        )
        .await?;
        let start = std::time::Instant::now();
        while start.elapsed() < Duration::from_secs(SHUTDOWN_SECONDS) {
            tokio::time::sleep(Duration::from_secs(3)).await;
            let o = self
                .props("VirtualMachine", &["runtime.powerState"], Some(&mo))
                .await?;
            if o.first()
                .is_some_and(|o| o.text("runtime.powerState") == "poweredOff")
            {
                return Ok(());
            }
        }
        Err(format!(
            "the VM did not shut down within {SHUTDOWN_SECONDS} s"
        ))
    }

    pub async fn power_on(&self, vm: &Vm) -> Result<(), String> {
        self.task(
            &format!(
                "<PowerOnVM_Task>{}</PowerOnVM_Task>",
                Self::vm_mo(vm).xml("_this")
            ),
            SLOW_LIMIT,
        )
        .await
        .map(drop)
    }

    fn file_url(&self, p: &DsPath) -> Result<String, String> {
        let s = self.store(&p.ds)?;
        Ok(file_url(&self.url, &self.dcs[s.dc].name, p))
    }

    /// HEAD: a GET of a disk a running VM holds fails (500), HEAD works.
    pub async fn size(&self, p: &DsPath) -> Result<Option<u64>, String> {
        let resp = self
            .http
            .head(self.file_url(p)?)
            .header("Cookie", self.cookie.as_str())
            .timeout(LIMIT)
            .send()
            .await
            .map_err(|e| format!("{p}: {}", error_chain(&e)))?;
        match resp.status().as_u16() {
            404 => Ok(None),
            // The header: a HEAD answer's own body is empty.
            200 => resp
                .headers()
                .get("content-length")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse().ok())
                .map(Some)
                .ok_or_else(|| format!("{p}: the host gave no size")),
            s => Err(format!("{p}: the host answered {s}")),
        }
    }

    pub async fn read_text(&self, p: &DsPath, max: u64) -> Result<String, String> {
        let resp = self
            .http
            .get(self.file_url(p)?)
            .header("Cookie", self.cookie.as_str())
            .timeout(LIMIT)
            .send()
            .await
            .map_err(|e| format!("{p}: {}", error_chain(&e)))?;
        if !resp.status().is_success() {
            return Err(format!("{p}: the host answered {}", resp.status().as_u16()));
        }
        if resp.content_length().is_none_or(|n| n > max) {
            return Err(format!("{p} is larger than expected"));
        }
        resp.text()
            .await
            .map_err(|e| format!("{p}: {}", error_chain(&e)))
    }

    fn dc_of(&self, ds: &str) -> Result<&Dc, String> {
        Ok(&self.dcs[self.store(ds)?.dc])
    }

    pub async fn clone_disk(&self, from: &DsPath, to: &DsPath) -> Result<(), String> {
        let dc = self.dc_of(&from.ds)?.mo.xml("sourceDatacenter");
        let dc2 = self.dc_of(&to.ds)?.mo.xml("destDatacenter");
        self.task(
            &format!(
                "<CopyVirtualDisk_Task>{}<sourceName>{}</sourceName>{dc}<destName>{}</destName>{dc2}<destSpec xsi:type=\"VirtualDiskSpec\"><diskType>thin</diskType><adapterType>lsiLogic</adapterType></destSpec><force>false</force></CopyVirtualDisk_Task>",
                self.disk_manager.xml("_this"),
                esc(&from.to_string()),
                esc(&to.to_string()),
            ),
            SLOW_LIMIT,
        )
        .await
        .map(drop)
        .map_err(|e| format!("copying {from}: {e}"))
    }

    pub async fn mkdir(&self, p: &DsPath) -> Result<(), String> {
        self.call(
            &format!(
                "<MakeDirectory>{}<name>{}</name>{}<createParentDirectories>false</createParentDirectories></MakeDirectory>",
                self.file_manager.xml("_this"),
                esc(&p.to_string()),
                self.dc_of(&p.ds)?.mo.xml("datacenter")
            ),
            LIMIT,
        )
        .await
        .map(drop)
        .map_err(|e| format!("{p}: {e}"))
    }

    pub async fn remove_dir(&self, p: &DsPath) -> Result<(), String> {
        if p.path.contains('/') {
            return Err(format!("{p}: not a restore folder"));
        }
        self.task(
            &format!(
                "<DeleteDatastoreFile_Task>{}<name>{}</name>{}</DeleteDatastoreFile_Task>",
                self.file_manager.xml("_this"),
                esc(&p.to_string()),
                self.dc_of(&p.ds)?.mo.xml("datacenter")
            ),
            SLOW_LIMIT,
        )
        .await
        .map(drop)
    }

    pub async fn write(
        &self,
        p: &DsPath,
        size: u64,
        data: &mut (dyn AsyncRead + Unpin + Send),
    ) -> Result<(), String> {
        let (tx, rx) = tokio::sync::mpsc::channel::<Result<Vec<u8>, std::io::Error>>(4);
        let body = reqwest::Body::wrap_stream(futures_util::stream::unfold(rx, |mut rx| async {
            rx.recv().await.map(|c| (c, rx))
        }));
        let send = self
            .http
            .put(self.file_url(p)?)
            .header("Cookie", self.cookie.as_str())
            .header("Content-Type", "application/octet-stream")
            .header("Content-Length", size)
            .body(body)
            .send();
        let feed = async move {
            let mut left = size;
            let mut buf = vec![0u8; 256 * 1024];
            while left > 0 {
                let want = usize::try_from(left.min(buf.len() as u64)).unwrap_or(buf.len());
                let n = data
                    .read(&mut buf[..want])
                    .await
                    .map_err(|e| format!("reading the backup: {e}"))?;
                if n == 0 {
                    return Err("the backup ends too early".to_string());
                }
                left -= n as u64;
                if tx.send(Ok(buf[..n].to_vec())).await.is_err() {
                    break;
                }
            }
            Ok(())
        };
        let (sent, fed) = tokio::join!(send, feed);
        fed?;
        let resp = sent.map_err(|e| format!("writing {p}: {}", error_chain(&e)))?;
        if resp.status().is_success() {
            Ok(())
        } else {
            Err(format!(
                "writing {p}: the host answered {}",
                resp.status().as_u16()
            ))
        }
    }

    pub async fn register(&self, vmx: &DsPath, name: &str) -> Result<Vm, String> {
        let s = self.store(&vmx.ds)?;
        let host = s.hosts.first().ok_or("no host mounts this datastore")?;
        let parent = self.props("HostSystem", &["parent"], Some(host)).await?;
        let cr = parent
            .first()
            .and_then(|o| o.get("parent"))
            .map(X::mo)
            .ok_or("the host has no compute resource")?;
        let pool = self
            .props(&cr.ty, &["resourcePool"], Some(&cr))
            .await?
            .first()
            .and_then(|o| o.get("resourcePool"))
            .map(X::mo)
            .ok_or("no resource pool")?;
        let r = self
            .task(
                &format!(
                    "<RegisterVM_Task>{}<path>{}</path><name>{}</name><asTemplate>false</asTemplate>{}{}</RegisterVM_Task>",
                    self.dcs[s.dc].vm_folder.xml("_this"),
                    esc(&vmx.to_string()),
                    esc(name),
                    pool.xml("pool"),
                    host.xml("host")
                ),
                SLOW_LIMIT,
            )
            .await?;
        let mo = Mo::new("VirtualMachine", &r.text);
        self.props("VirtualMachine", Self::VM_PROPS, Some(&mo))
            .await?
            .first()
            .and_then(Self::vm_of)
            .ok_or_else(|| "the new VM is not listed".to_string())
    }

    pub fn reach(&self) -> Reach {
        Reach::Api {
            url: self.url.clone(),
            pin: self.pin.clone(),
            cookie: self.cookie.to_string(),
            dcs: self
                .stores
                .iter()
                .map(|s| (s.name.clone(), self.dcs[s.dc].name.clone()))
                .collect(),
        }
    }
}

fn file_url(base: &str, dc: &str, p: &DsPath) -> String {
    format!(
        "{base}/folder/{}?dcPath={}&dsName={}",
        enc(&p.path, true),
        enc(dc, false),
        enc(&p.ds, false)
    )
}

fn walk_snapshots(x: &X, out: &mut Vec<Snap>) {
    for k in &x.kids {
        if k.tag == "rootSnapshotList" || k.tag == "childSnapshotList" {
            if let Some(s) = k.get("snapshot") {
                out.push(Snap {
                    name: k.text_of("name").to_string(),
                    handle: s.text.clone(),
                });
            }
            walk_snapshots(k, out);
        }
    }
}

/// The files, read through `/folder` in the agent's session, into the
/// tar on `out`.
pub async fn export<W: AsyncWrite + Unpin>(
    reach: &Reach,
    items: &[Item],
    out: &mut W,
) -> Result<(), String> {
    let Reach::Api {
        url,
        pin,
        cookie,
        dcs,
    } = reach
    else {
        return Err("not an API export".into());
    };
    let dcs: HashMap<&str, &str> = dcs.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
    let http = client(Some(pin), Arc::default())?;
    let err = |e: std::io::Error| format!("writing the backup stream: {e}");
    for i in items {
        if let Some(t) = &i.text {
            tar::write_file(out, &i.name, i.size, &mut t.as_bytes()).await?;
            continue;
        }
        let from = i.from.as_ref().ok_or("an item without a source")?;
        let dc = dcs
            .get(from.ds.as_str())
            .ok_or_else(|| format!("{from}: unknown datastore"))?;
        let mut resp = http
            .get(file_url(url, dc, from))
            .header("Cookie", cookie.as_str())
            .send()
            .await
            .map_err(|e| format!("{from}: {}", error_chain(&e)))?;
        if !resp.status().is_success() {
            return Err(format!(
                "{from}: the host answered {}",
                resp.status().as_u16()
            ));
        }
        out.write_all(&tar::header(&i.name, i.size, now())?)
            .await
            .map_err(err)?;
        let mut got = 0u64;
        while let Some(c) = resp
            .chunk()
            .await
            .map_err(|e| format!("reading {from}: {}", error_chain(&e)))?
        {
            got += c.len() as u64;
            if got > i.size {
                return Err(format!("{} grew during the backup", i.name));
            }
            out.write_all(&c).await.map_err(err)?;
        }
        if got != i.size {
            return Err(format!(
                "{} ended after {got} of {} bytes; it changed during the backup",
                i.name, i.size
            ));
        }
        out.write_all(&[0u8; tar::BLOCK][..tar::padding(i.size)])
            .await
            .map_err(err)?;
    }
    out.flush().await.map_err(err)
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_and_faults() {
        let ok = r#"<?xml version="1.0"?><soapenv:Envelope xmlns:soapenv="http://schemas.xmlsoap.org/soap/envelope/" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance"><soapenv:Body><RetrievePropertiesExResponse xmlns="urn:vim25"><returnval><objects><obj type="VirtualMachine">vm-12</obj><propSet><name>name</name><val xsi:type="xsd:string">web &amp; db</val></propSet></objects></returnval></RetrievePropertiesExResponse></soapenv:Body></soapenv:Envelope>"#;
        let x = parse(ok).unwrap();
        let o = x.get("returnval").unwrap().get("objects").unwrap();
        assert_eq!(
            o.get("obj").unwrap().mo(),
            Mo::new("VirtualMachine", "vm-12")
        );
        assert_eq!(o.find("val").unwrap().text, "web & db");
        let f = r#"<soapenv:Envelope xmlns:soapenv="http://schemas.xmlsoap.org/soap/envelope/"><soapenv:Body><soapenv:Fault><faultcode>ServerFaultCode</faultcode><faultstring>Current license or ESXi version prohibits execution of the requested operation.</faultstring><detail><RestrictedVersionFault xmlns="urn:vim25"/></detail></soapenv:Fault></soapenv:Body></soapenv:Envelope>"#;
        assert_eq!(parse(f).unwrap_err(), LICENCE_HINT);
        let f = r#"<soapenv:Envelope xmlns:soapenv="http://schemas.xmlsoap.org/soap/envelope/"><soapenv:Body><soapenv:Fault><faultstring>Cannot complete login due to an incorrect user name or password.</faultstring><detail><InvalidLoginFault xmlns="urn:vim25"/></detail></soapenv:Fault></soapenv:Body></soapenv:Envelope>"#;
        assert!(parse(f).unwrap_err().contains("refused"));
    }

    #[test]
    fn urls_and_escaping() {
        let p = DsPath::parse("[data store] web 01/web#1.vmx").unwrap();
        assert_eq!(
            file_url("https://esx", "ha-datacenter", &p),
            "https://esx/folder/web%2001/web%231.vmx?dcPath=ha-datacenter&dsName=data%20store"
        );
        assert_eq!(esc("a<b>&'\""), "a&lt;b&gt;&amp;&apos;&quot;");
        assert_eq!(
            Mo::new("Folder", "group-v3").xml("_this"),
            r#"<_this type="Folder">group-v3</_this>"#
        );
    }

    #[test]
    fn snapshot_trees() {
        let x = X {
            tag: "val".into(),
            kids: vec![X {
                tag: "rootSnapshotList".into(),
                kids: vec![
                    X {
                        tag: "name".into(),
                        text: "a".into(),
                        ..X::default()
                    },
                    X {
                        tag: "snapshot".into(),
                        ty: "VirtualMachineSnapshot".into(),
                        text: "snapshot-1".into(),
                        ..X::default()
                    },
                    X {
                        tag: "childSnapshotList".into(),
                        kids: vec![
                            X {
                                tag: "name".into(),
                                text: "magpiebox-x-1".into(),
                                ..X::default()
                            },
                            X {
                                tag: "snapshot".into(),
                                text: "snapshot-2".into(),
                                ..X::default()
                            },
                        ],
                        ..X::default()
                    },
                ],
                ..X::default()
            }],
            ..X::default()
        };
        let mut out = Vec::new();
        walk_snapshots(&x, &mut out);
        assert_eq!(out.len(), 2);
        assert_eq!(
            (out[1].name.as_str(), out[1].handle.as_str()),
            ("magpiebox-x-1", "snapshot-2")
        );
    }
}
