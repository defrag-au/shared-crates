use http_client::{HttpClient, HttpMethod};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::PinataError;

const BASE_URL: &str = "https://api.pinata.cloud/v3";
const USER_AGENT: &str = "DefragPinataClient/1.0 (+https://defrag.au)";
/// The v3 upload endpoint: one file per request, no folders.
const UPLOAD_URL: &str = "https://uploads.pinata.cloud/v3/files";
/// The legacy pinning endpoint — the one Pinata documents for a folder
/// upload (v3 "currently does not support folder uploads").
const PIN_FILE_TO_IPFS_URL: &str = "https://api.pinata.cloud/pinning/pinFileToIPFS";

/// The CID an upload is given — Pinata's `cid_version`. Per Pinata's docs,
/// `V1` (its default) matches `ipfs add --cid-version=1` (raw leaves, 256
/// KiB chunks, 174 links) and `V0` matches plain `ipfs add`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CidVersion {
    V0,
    V1,
}

pub struct PinataApi {
    pub jwt: Option<String>,
    pub client: HttpClient,
}

impl Default for PinataApi {
    fn default() -> Self {
        Self::new()
    }
}

impl PinataApi {
    pub fn new() -> Self {
        Self {
            jwt: None,
            client: HttpClient::new()
                .with_user_agent("DefragPinataClient/1.0 (+https://defrag.au)")
                .with_header("Accept", "application/json")
                .with_header("Content-Type", "application/json"),
        }
    }

    pub fn with_jwt(jwt: impl Into<String>) -> Self {
        let jwt = jwt.into();
        let auth_header = format!("Bearer {jwt}");
        Self {
            jwt: Some(jwt),
            client: HttpClient::new()
                .with_user_agent("DefragPinataClient/1.0 (+https://defrag.au)")
                .with_header("Accept", "application/json")
                .with_header("Content-Type", "application/json")
                .with_header("Authorization", &auth_header),
        }
    }

    pub async fn request<T: Serialize, R: DeserializeOwned>(
        &self,
        method: HttpMethod,
        url: &str,
        body: Option<&T>,
    ) -> Result<R, PinataError> {
        self.client
            .request(method, url, body)
            .await
            .map_err(PinataError::Request)
    }

    /// Pin an existing CID to Pinata.
    ///
    /// This tells Pinata to fetch and pin content that already exists on IPFS.
    /// Useful for preserving content hosted by others.
    pub async fn pin_by_cid(
        &self,
        cid: &str,
        name: Option<&str>,
    ) -> Result<PinByCidResponse, PinataError> {
        let url = format!("{BASE_URL}/files/public/pin_by_cid");

        let request = PinByCidRequest {
            cid: cid.to_string(),
            name: name.map(|s| s.to_string()),
            group_id: None,
            keyvalues: None,
            host_nodes: None,
        };

        let response: PinByCidApiResponse =
            self.request(HttpMethod::POST, &url, Some(&request)).await?;

        Ok(response.data)
    }

    /// [`PinataApi::pin_by_cid`], telling Pinata which IPFS nodes hold the
    /// content (`host_nodes`, multiaddrs) so it connects to them directly
    /// rather than searching the network — the way to pin something only a
    /// local node has (a release folder added to kubo), e.g.
    /// `/ip4/203.0.113.7/tcp/4001/p2p/12D3Koo…`.
    pub async fn pin_by_cid_from(
        &self,
        cid: &str,
        name: Option<&str>,
        host_nodes: Vec<String>,
    ) -> Result<PinByCidResponse, PinataError> {
        let url = format!("{BASE_URL}/files/public/pin_by_cid");
        let request = PinByCidRequest {
            cid: cid.to_string(),
            name: name.map(|s| s.to_string()),
            group_id: None,
            keyvalues: None,
            host_nodes: (!host_nodes.is_empty()).then_some(host_nodes),
        };
        let response: PinByCidApiResponse =
            self.request(HttpMethod::POST, &url, Some(&request)).await?;
        Ok(response.data)
    }

    /// The public file pinned under `cid`, if Pinata holds one — the check
    /// that a pin finished, by the content rather than by the request.
    pub async fn find_file_by_cid(&self, cid: &str) -> Result<Option<PinataFile>, PinataError> {
        let url = format!("{BASE_URL}/files/public?cid={cid}");
        let response: FilesListResponse =
            self.request::<(), _>(HttpMethod::GET, &url, None).await?;
        Ok(response.data.files.into_iter().next())
    }

    /// Upload one file to public IPFS (`POST uploads.pinata.cloud/v3/files`):
    /// what Pinata recorded, its CID included. Uploading bytes Pinata already
    /// holds is not an error; the answer says so (`is_duplicate`).
    pub async fn upload_public_file(
        &self,
        file_name: &str,
        bytes: &[u8],
        name: Option<&str>,
        cid_version: CidVersion,
    ) -> Result<UploadedFile, PinataError> {
        let version = match cid_version {
            CidVersion::V0 => "v0",
            CidVersion::V1 => "v1",
        };
        let mut form = Multipart::default();
        form.text("network", "public");
        form.text("cid_version", version);
        if let Some(name) = name {
            form.text("name", name);
        }
        form.file("file", file_name, bytes);
        let response: UploadResponse = self.post_form(UPLOAD_URL, form).await?;
        Ok(response.data)
    }

    /// Upload a folder to public IPFS as one directory: `files` are paths
    /// inside it (`"1"`, `"art/1.webp"`) and their bytes. Through the legacy
    /// `pinFileToIPFS`, each file a `file` part named `<folder>/<path>` — the
    /// form Pinata documents for folders. The answer's CID is the folder's.
    pub async fn upload_public_folder(
        &self,
        folder: &str,
        files: &[(String, Vec<u8>)],
        cid_version: CidVersion,
    ) -> Result<PinnedFolder, PinataError> {
        let metadata = serde_json::to_string(&PinataMetadata { name: folder })
            .map_err(|e| PinataError::Decode(e.to_string()))?;
        let options = serde_json::to_string(&PinataOptions {
            cid_version: match cid_version {
                CidVersion::V0 => 0,
                CidVersion::V1 => 1,
            },
        })
        .map_err(|e| PinataError::Decode(e.to_string()))?;
        let mut form = Multipart::default();
        for (path, bytes) in files {
            form.file("file", &format!("{folder}/{path}"), bytes);
        }
        form.text("pinataMetadata", &metadata);
        form.text("pinataOptions", &options);
        self.post_form(PIN_FILE_TO_IPFS_URL, form).await
    }

    /// POST a multipart form with the JWT, and read the JSON answer. Not the
    /// JSON client: its `Content-Type: application/json` would be sent
    /// alongside the form's own.
    async fn post_form<R: DeserializeOwned>(
        &self,
        url: &str,
        form: Multipart,
    ) -> Result<R, PinataError> {
        let jwt = self.jwt.as_deref().ok_or(PinataError::NoJwt)?;
        let client = HttpClient::new()
            .with_user_agent(USER_AGENT)
            .with_header("Accept", "application/json")
            .with_header("Authorization", &format!("Bearer {jwt}"));
        let (content_type, body) = form.finish();
        let response = client.post_bytes(url, &content_type, &body).await?;
        if !(200..300).contains(&response.status_code) {
            return Err(PinataError::Rejected {
                status: response.status_code,
                body: response.body,
            });
        }
        serde_json::from_str(&response.body)
            .map_err(|e| PinataError::Decode(format!("{e}: {}", response.body)))
    }

    /// The public groups whose name contains `name` (Pinata's `?name=`
    /// filter), all pages.
    pub async fn list_groups(&self, name: &str) -> Result<Vec<Group>, PinataError> {
        let mut groups = Vec::new();
        let mut page_token: Option<String> = None;
        loop {
            let mut url = format!(
                "{BASE_URL}/groups/public?limit=100&name={}",
                percent_encode(name)
            );
            if let Some(token) = &page_token {
                url.push_str(&format!("&pageToken={}", percent_encode(token)));
            }
            let response: GroupsListResponse =
                self.request::<(), _>(HttpMethod::GET, &url, None).await?;
            let count = response.data.groups.len();
            groups.extend(response.data.groups);
            match response.data.next_page_token {
                Some(token) if !token.is_empty() && count > 0 => page_token = Some(token),
                _ => break,
            }
        }
        Ok(groups)
    }

    /// The public group named exactly `name`, created if there is none —
    /// so a run repeated (or resumed) files into the same group.
    pub async fn ensure_group(&self, name: &str) -> Result<Group, PinataError> {
        if let Some(group) = self
            .list_groups(name)
            .await?
            .into_iter()
            .find(|group| group.name == name)
        {
            return Ok(group);
        }
        let response: GroupResponse = self
            .request(
                HttpMethod::POST,
                &format!("{BASE_URL}/groups/public"),
                Some(&CreateGroupRequest { name }),
            )
            .await?;
        Ok(response.data)
    }

    /// Put a public file (by Pinata's file `id`, not its CID) into a group.
    /// Adding a file already in the group is harmless.
    pub async fn add_file_to_group(&self, file_id: &str, group_id: &str) -> Result<(), PinataError> {
        let url = format!("{BASE_URL}/groups/public/{group_id}/ids/{file_id}");
        let _: Acknowledged = self.request::<(), _>(HttpMethod::PUT, &url, None).await?;
        Ok(())
    }

    /// The pin-by-CID queue: every request Pinata holds, all pages, newest
    /// state each. Filter by CID on the caller's side; poll it to wait for a
    /// pin (this crate keeps no runtime, so the waiting is the caller's).
    pub async fn pin_requests(&self) -> Result<Vec<PinJob>, PinataError> {
        let mut jobs = Vec::new();
        let mut page_token: Option<String> = None;
        loop {
            let mut url = format!("{BASE_URL}/files/public/pin_by_cid?limit=100");
            if let Some(token) = &page_token {
                url.push_str(&format!("&pageToken={token}"));
            }
            let response: PinRequestsResponse =
                self.request::<(), _>(HttpMethod::GET, &url, None).await?;
            let count = response.data.jobs.len();
            jobs.extend(response.data.jobs);
            // Pinata can hand back a page token with an empty page.
            match response.data.next_page_token {
                Some(token) if !token.is_empty() && count > 0 => page_token = Some(token),
                _ => break,
            }
        }
        Ok(jobs)
    }
}

/// A file Pinata took from [`PinataApi::upload_public_file`] (the v3
/// upload's `data`).
#[derive(Debug, Clone, Deserialize)]
pub struct UploadedFile {
    pub id: String,
    pub name: Option<String>,
    pub cid: String,
    pub size: Option<u64>,
    pub mime_type: Option<String>,
    /// Pinata already held these bytes.
    #[serde(default)]
    pub is_duplicate: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct UploadResponse {
    data: UploadedFile,
}

/// A folder Pinata took from [`PinataApi::upload_public_folder`] (the legacy
/// `pinFileToIPFS` answer).
#[derive(Debug, Clone, Deserialize)]
pub struct PinnedFolder {
    #[serde(rename = "IpfsHash")]
    pub cid: String,
    #[serde(rename = "PinSize")]
    pub pin_size: u64,
    #[serde(rename = "Timestamp")]
    pub timestamp: String,
    #[serde(default, rename = "isDuplicate")]
    pub is_duplicate: Option<bool>,
}

#[derive(Serialize)]
struct PinataMetadata<'a> {
    name: &'a str,
}

#[derive(Serialize)]
struct PinataOptions {
    #[serde(rename = "cidVersion")]
    cid_version: u8,
}

/// A `multipart/form-data` body, built by hand so it goes through
/// `post_bytes` on every target (the Worker one included).
#[derive(Default)]
struct Multipart {
    parts: Vec<(String, Vec<u8>)>,
}

impl Multipart {
    fn text(&mut self, name: &str, value: &str) {
        self.parts.push((
            format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n"),
            value.as_bytes().to_vec(),
        ));
    }

    fn file(&mut self, name: &str, file_name: &str, bytes: &[u8]) {
        self.parts.push((
            format!(
                "Content-Disposition: form-data; name=\"{name}\"; filename=\"{file_name}\"\r\n\
                 Content-Type: application/octet-stream\r\n\r\n"
            ),
            bytes.to_vec(),
        ));
    }

    /// The content type (with its boundary) and the body. The boundary is
    /// one that appears in no part, so no file's bytes can end a part early.
    fn finish(self) -> (String, Vec<u8>) {
        let boundary = (0u64..)
            .map(|n| format!("defrag-pinata-form-{n:016x}"))
            .find(|boundary| {
                !self.parts.iter().any(|(_, bytes)| {
                    bytes
                        .windows(boundary.len())
                        .any(|window| window == boundary.as_bytes())
                })
            })
            .unwrap_or_default();
        let mut body = Vec::new();
        for (head, bytes) in &self.parts {
            body.extend_from_slice(format!("--{boundary}\r\n{head}").as_bytes());
            body.extend_from_slice(bytes);
            body.extend_from_slice(b"\r\n");
        }
        body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
        (format!("multipart/form-data; boundary={boundary}"), body)
    }
}

/// A group of files (`/v3/groups/public`), as Pinata's app shows them.
#[derive(Debug, Clone, Deserialize)]
pub struct Group {
    pub id: String,
    pub name: String,
    pub created_at: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GroupResponse {
    data: Group,
}

#[derive(Debug, Deserialize)]
struct GroupsListResponse {
    data: GroupsData,
}

#[derive(Debug, Deserialize)]
struct GroupsData {
    #[serde(default, deserialize_with = "null_as_empty")]
    groups: Vec<Group>,
    #[serde(alias = "nextPageToken")]
    next_page_token: Option<String>,
}

#[derive(Serialize)]
struct CreateGroupRequest<'a> {
    name: &'a str,
}

/// An answer with nothing to read (`{"data":null}`); its fields are ignored.
#[derive(Deserialize)]
struct Acknowledged {}

/// `text` safe to put in a query string: unreserved characters kept, every
/// other byte `%XX`.
fn percent_encode(text: &str) -> String {
    text.bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (byte as char).to_string()
            }
            _ => format!("%{byte:02X}"),
        })
        .collect()
}

/// A file Pinata holds (`GET /v3/files/public`).
#[derive(Debug, Clone, Deserialize)]
pub struct PinataFile {
    pub id: String,
    pub name: Option<String>,
    pub cid: String,
    pub group_id: Option<String>,
    pub mime_type: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Deserialize)]
struct FilesListResponse {
    data: FilesData,
}

#[derive(Debug, Deserialize)]
struct FilesData {
    files: Vec<PinataFile>,
}

/// A request in the pin-by-CID queue.
#[derive(Debug, Clone, Deserialize)]
pub struct PinJob {
    pub id: String,
    pub cid: String,
    pub name: Option<String>,
    pub status: String,
    pub group_id: Option<String>,
    pub date_queued: String,
}

impl PinJob {
    /// What the job's status means for whoever is waiting on it.
    pub fn state(&self) -> PinState {
        PinState::of(&self.status)
    }
}

/// A pin-by-CID job's status, grouped by what a waiting caller does next.
/// The statuses are the ones the viewer's ingest client met in practice
/// (hodlcroft/viewer `crates/ingest/src/pinata.rs`, `wait_for_pins`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinState {
    /// Still working (`prechecking`, `searching`, `retrieving`) or queued
    /// behind Pinata's ~250 active jobs (`backfilled`): keep waiting.
    Pending,
    /// Given up (`expired`, `over_free_limit`, `over_max_size`,
    /// `invalid_object`, `bad_host_node`): the pin will not happen.
    Failed,
    /// Any other status — not one of the above. Finished jobs leave the
    /// queue, so confirm a pin with [`PinataApi::find_file_by_cid`].
    Other,
}

impl PinState {
    pub fn of(status: &str) -> Self {
        match status {
            "prechecking" | "searching" | "retrieving" | "backfilled" => Self::Pending,
            "expired" | "over_free_limit" | "over_max_size" | "invalid_object"
            | "bad_host_node" => Self::Failed,
            _ => Self::Other,
        }
    }
}

#[derive(Debug, Deserialize)]
struct PinRequestsResponse {
    data: PinRequestsData,
}

#[derive(Debug, Deserialize)]
struct PinRequestsData {
    #[serde(default, deserialize_with = "null_as_empty")]
    jobs: Vec<PinJob>,
    #[serde(alias = "nextPageToken")]
    next_page_token: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pin_status_says_whether_to_keep_waiting() {
        for status in ["prechecking", "searching", "retrieving", "backfilled"] {
            assert_eq!(PinState::of(status), PinState::Pending, "{status}");
        }
        for status in [
            "expired",
            "over_free_limit",
            "over_max_size",
            "invalid_object",
            "bad_host_node",
        ] {
            assert_eq!(PinState::of(status), PinState::Failed, "{status}");
        }
        assert_eq!(PinState::of("pinned"), PinState::Other);
    }

    /// The form a folder upload sends: each part framed by the boundary the
    /// content type names, a file under its path, and nothing after the
    /// closing boundary.
    #[test]
    fn a_form_frames_every_part_with_its_boundary() {
        let mut form = Multipart::default();
        form.text("network", "public");
        form.file("file", "drop/1", b"{\"name\":\"Lab #001\"}");
        let (content_type, body) = form.finish();
        let boundary = content_type
            .strip_prefix("multipart/form-data; boundary=")
            .unwrap();
        let body = String::from_utf8(body).unwrap();
        assert_eq!(
            body,
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"network\"\r\n\r\npublic\r\n\
                 --{boundary}\r\nContent-Disposition: form-data; name=\"file\"; \
                 filename=\"drop/1\"\r\nContent-Type: application/octet-stream\r\n\r\n\
                 {{\"name\":\"Lab #001\"}}\r\n--{boundary}--\r\n"
            )
        );
    }

    /// A file that happens to hold the first boundary gets another one.
    #[test]
    fn a_boundary_never_appears_inside_a_part() {
        let mut form = Multipart::default();
        form.file("file", "x", b"..--defrag-pinata-form-0000000000000000..");
        let (content_type, _) = form.finish();
        assert!(content_type.ends_with("defrag-pinata-form-0000000000000001"));
    }

    /// The shapes Pinata documents for the group endpoints
    /// (docs.pinata.cloud create-group, list-groups, add-file-to-group).
    #[test]
    fn group_answers_parse() {
        let list: GroupsListResponse = serde_json::from_str(
            r#"{"data":{"groups":[{"id":"g-1","name":"loops","is_public":false,"created_at":"2026-12-06T00:00:00Z"}],"next_page_token":""}}"#,
        )
        .unwrap();
        assert_eq!(list.data.groups[0].id, "g-1");
        assert_eq!(list.data.groups[0].name, "loops");
        let empty: GroupsListResponse =
            serde_json::from_str(r#"{"data":{"groups":null,"next_page_token":null}}"#).unwrap();
        assert!(empty.data.groups.is_empty());
        let _: Acknowledged = serde_json::from_str(r#"{"data":null}"#).unwrap();
    }

    #[test]
    fn a_group_name_is_encoded_for_the_query() {
        assert_eq!(
            percent_encode("PERPs Test Mint · loops"),
            "PERPs%20Test%20Mint%20%C2%B7%20loops"
        );
        assert_eq!(percent_encode("perps-test-mint_1.mp4"), "perps-test-mint_1.mp4");
    }

    #[test]
    fn upload_answers_parse() {
        let file: UploadResponse = serde_json::from_str(
            r#"{"data":{"id":"0195","name":"1.webp","cid":"bafkreiexample","created_at":"2026-11-30T00:00:00Z","size":13,"number_of_files":1,"mime_type":"image/webp","user_id":"u","group_id":null,"is_duplicate":false}}"#,
        )
        .unwrap();
        assert_eq!(file.data.cid, "bafkreiexample");
        let folder: PinnedFolder = serde_json::from_str(
            r#"{"IpfsHash":"bafybeiexample","PinSize":1024,"Timestamp":"2026-11-30T00:00:00Z"}"#,
        )
        .unwrap();
        assert_eq!(folder.cid, "bafybeiexample");
        assert_eq!(folder.is_duplicate, None);
    }
}

/// Pinata sends `"jobs": null` for an empty queue.
fn null_as_empty<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Ok(Option::<Vec<T>>::deserialize(deserializer)?.unwrap_or_default())
}

/// Request body for pin_by_cid
#[derive(Debug, Serialize)]
pub struct PinByCidRequest {
    pub cid: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keyvalues: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_nodes: Option<Vec<String>>,
}

/// API wrapper response
#[derive(Debug, Deserialize)]
struct PinByCidApiResponse {
    data: PinByCidResponse,
}

/// Response from pin_by_cid
#[derive(Debug, Clone, Deserialize)]
pub struct PinByCidResponse {
    pub id: String,
    pub name: Option<String>,
    pub cid: String,
    pub status: String,
    pub date_queued: Option<String>,
    #[serde(default)]
    pub keyvalues: Option<serde_json::Value>,
    pub group_id: Option<String>,
}
