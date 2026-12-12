//! Documentation catalog and byte allowance. The quota and every reservation share an org partition.

use azure_data_cosmos::TransactionalBatch;
use azure_data_cosmos::options::{BatchDeleteOptions, BatchReplaceOptions, Precondition};
use ck_protocol::MAX_DOCS_ARCHIVE_BYTES;
use serde::{Deserialize, Serialize};

use super::{ATTEMPTS, CosmosStore, failed};
use crate::documentation::DocUpload;
use crate::store::StoreError;

const QUOTA: &str = "docs-quota";

#[derive(Serialize, Deserialize)]
struct Quota {
    id: String,
    pk: String,
    bytes: u64,
}

#[derive(Serialize, Deserialize)]
struct UploadDoc {
    id: String,
    pk: String,
    kind: String,
    #[serde(flatten)]
    upload: DocUpload,
}

fn upload_id(id: &str) -> String {
    format!("doc:{id}")
}

impl CosmosStore {
    pub(super) fn x_doc_upload(
        &self,
        org: &str,
        id: &str,
    ) -> Result<Option<DocUpload>, StoreError> {
        Ok(self
            .read::<UploadDoc>(org, &upload_id(id))?
            .map(|(doc, _)| doc.upload))
    }

    pub(super) fn x_doc_uploads(&self, org: &str) -> Result<Vec<DocUpload>, StoreError> {
        Ok(self
            .query_docs::<UploadDoc>(org, "SELECT * FROM c WHERE c.kind = 'doc-upload'", &[])?
            .into_iter()
            .map(|doc| doc.upload)
            .collect())
    }

    pub(super) fn x_reserve_doc(
        &self,
        org: &str,
        upload: &DocUpload,
    ) -> Result<Option<DocUpload>, StoreError> {
        let doc = UploadDoc {
            id: upload_id(&upload.file.id),
            pk: org.to_owned(),
            kind: "doc-upload".to_owned(),
            upload: upload.clone(),
        };
        for _ in 0..ATTEMPTS {
            // Read the quota first, so a concurrent reservation invalidates the batch's ETag.
            let quota = self.read::<Quota>(org, QUOTA)?;
            if let Some((existing, _)) = self.read::<UploadDoc>(org, &doc.id)? {
                return Ok(Some(existing.upload));
            }
            let used = quota.as_ref().map_or(0, |(value, _)| value.bytes);
            let Some(bytes) = used
                .checked_add(upload.file.size)
                .filter(|bytes| *bytes <= MAX_DOCS_ARCHIVE_BYTES)
            else {
                return Ok(None);
            };
            let next = Quota {
                id: QUOTA.to_owned(),
                pk: org.to_owned(),
                bytes,
            };
            let batch = TransactionalBatch::new(org.to_owned());
            let batch = if let Some((_, etag)) = quota {
                batch.replace_item(
                    QUOTA,
                    &next,
                    Some(
                        BatchReplaceOptions::default()
                            .with_precondition(Precondition::if_match(etag)),
                    ),
                )
            } else {
                batch.create_item(&next)
            }
            .map_err(failed)?;
            let batch = batch.create_item(&doc).map_err(failed)?;
            if self.commit(batch)? {
                return Ok(Some(upload.clone()));
            }
        }
        Err(failed("the document allowance changed too many times"))
    }

    pub(super) fn x_publish_doc(
        &self,
        org: &str,
        upload: &DocUpload,
        sha: &str,
    ) -> Result<Option<DocUpload>, StoreError> {
        let id = upload_id(&upload.file.id);
        for _ in 0..ATTEMPTS {
            let Some((mut doc, etag)) = self.read::<UploadDoc>(org, &id)? else {
                return Ok(None);
            };
            if doc.upload.started != upload.started {
                return Ok(None);
            }
            if doc.upload.ready() {
                return Ok(Some(doc.upload));
            }
            sha.clone_into(&mut doc.upload.file.sha256);
            if self.replace_doc(org, &id, &doc, etag)? {
                return Ok(Some(doc.upload));
            }
        }
        Err(failed("the document changed too many times"))
    }

    pub(super) fn x_forget_doc(&self, org: &str, upload: &DocUpload) -> Result<bool, StoreError> {
        let id = upload_id(&upload.file.id);
        for _ in 0..ATTEMPTS {
            let Some((mut quota, quota_etag)) = self.read::<Quota>(org, QUOTA)? else {
                return Ok(false);
            };
            let Some((doc, etag)) = self.read::<UploadDoc>(org, &id)? else {
                return Ok(false);
            };
            if upload.started != doc.upload.started || upload.file.sha256 != doc.upload.file.sha256
            {
                return Ok(false);
            }
            quota.bytes = quota
                .bytes
                .checked_sub(doc.upload.file.size)
                .ok_or_else(|| failed("incorrect document allowance"))?;
            let batch = TransactionalBatch::new(org.to_owned())
                .replace_item(
                    QUOTA,
                    &quota,
                    Some(
                        BatchReplaceOptions::default()
                            .with_precondition(Precondition::if_match(quota_etag)),
                    ),
                )
                .map_err(failed)?
                .delete_item(
                    id.clone(),
                    Some(
                        BatchDeleteOptions::default()
                            .with_precondition(Precondition::if_match(etag)),
                    ),
                );
            if self.commit(batch)? {
                return Ok(true);
            }
        }
        Err(failed("the document allowance changed too many times"))
    }
}
