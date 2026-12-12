//! The allowed sites, in the partition of their organization. Id `sites:<sha256 of what it is for>`:
//! documents of their own, so saving a contest never drops its list. The list of a stick has the
//! `stick` field, so deleting the stick removes it.

use serde::{Deserialize, Serialize};

use super::{CosmosStore, StoreError};
use crate::sites::SiteScope;

#[derive(Serialize, Deserialize)]
struct SitesDoc {
    id: String,
    pk: String,
    kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    stick: Option<String>,
    scope: SiteScope,
    sites: Vec<String>,
}

fn doc_id(scope: &SiteScope) -> String {
    let (kind, name) = match scope {
        SiteScope::Contest(name) => ("contest", name),
        SiteScope::Stick(id) => ("stick", id),
        SiteScope::ContestFirewall(name) => ("contest-firewall", name),
        SiteScope::StickFirewall(id) => ("stick-firewall", id),
    };
    format!(
        "sites:{}",
        ck_crypto::sha256_hex(format!("{kind}\n{name}").as_bytes())
    )
}

impl CosmosStore {
    pub(super) fn x_put_site_list(
        &self,
        organization: &str,
        scope: &SiteScope,
        sites: Option<&[String]>,
    ) -> Result<(), StoreError> {
        let id = doc_id(scope);
        let Some(sites) = sites else {
            return self.delete_doc(organization, &id).map(|_| ());
        };
        let doc = SitesDoc {
            id: id.clone(),
            pk: organization.to_owned(),
            // Its own kind, so a Hub from before the firewall lists does not try to read them.
            kind: if scope.is_firewall() {
                "firewall"
            } else {
                "sites"
            }
            .to_owned(),
            stick: scope.stick().map(str::to_owned),
            scope: scope.clone(),
            sites: sites.to_vec(),
        };
        self.upsert_doc(organization, &id, &doc)
    }

    pub(super) fn x_site_list(
        &self,
        organization: &str,
        scope: &SiteScope,
    ) -> Result<Option<Vec<String>>, StoreError> {
        Ok(self
            .read::<SitesDoc>(organization, &doc_id(scope))?
            .map(|(doc, _)| doc.sites))
    }

    pub(super) fn x_site_lists(
        &self,
        organization: &str,
    ) -> Result<Vec<(SiteScope, Vec<String>)>, StoreError> {
        Ok(self
            .query_docs::<SitesDoc>(
                organization,
                "SELECT * FROM c WHERE c.pk = @pk AND c.kind IN ('sites', 'firewall')",
                &[("@pk", organization.into())],
            )?
            .into_iter()
            .map(|doc| (doc.scope, doc.sites))
            .collect())
    }
}
