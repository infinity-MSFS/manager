// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

use async_trait::async_trait;
use infinity_ipc::catalog::{
    Catalog, ChangelogEntry, EfbDocMeta, EntitlementsResponse, LiveryCatalog, PresignArtifact,
    Product,
};
use infinity_ipc::dto::Channel;
use infinity_ipc::{IpcError, IpcResult};

#[async_trait]
pub trait ContentProvider: Send + Sync + std::fmt::Debug {
    fn supports_entitlements(&self) -> bool {
        false
    }

    async fn catalog(&self, channel: Channel) -> IpcResult<Catalog>;

    /// A download URL for an artifact of `product`, as `channel`'s catalog
    /// lists it. Another channel may hold another release.
    async fn resolve_download(
        &self,
        product: &Product,
        channel: Channel,
        artifact: PresignArtifact,
    ) -> IpcResult<DownloadUrl>;

    /// Download URLs for packs of a product's depot (see
    /// `PackageSpec::depot`), in the order of `keys`. Every key is under
    /// the product's `depots/<id>/packs/` prefix. Called in batches, and
    /// again for keys whose URL expired.
    async fn resolve_depot_packs(
        &self,
        product: &Product,
        _channel: Channel,
        _keys: &[String],
    ) -> IpcResult<Vec<DownloadUrl>> {
        Err(IpcError::unsupported(format!(
            "this build cannot download {} in chunks",
            product.name
        )))
    }

    /// The channel's release notes, newest first.
    async fn changelog(
        &self,
        _product_id: &str,
        _channel: Channel,
    ) -> IpcResult<Vec<ChangelogEntry>> {
        Ok(Vec::new())
    }

    /// Liveries published for an aircraft, with download URLs.
    async fn liveries(&self, _product_id: &str) -> IpcResult<LiveryCatalog> {
        Err(IpcError::unsupported("this build has no livery source"))
    }

    /// Download URLs for packs of the depot an aircraft's liveries share
    /// (see [`Livery::depot`](infinity_ipc::catalog::Livery::depot)), on
    /// the same terms as [`Self::resolve_depot_packs`].
    async fn resolve_livery_packs(
        &self,
        _product_id: &str,
        _keys: &[String],
    ) -> IpcResult<Vec<DownloadUrl>> {
        Err(IpcError::unsupported(
            "this build cannot download liveries in chunks",
        ))
    }

    /// What the signed-in account owns. `None` when this build has no
    /// store: then only free products are available.
    async fn entitlements(&self) -> IpcResult<Option<EntitlementsResponse>> {
        Ok(None)
    }

    /// Manuals published for the EFB's documents tab.
    async fn efb_docs(&self) -> IpcResult<Vec<EfbDocMeta>> {
        Ok(Vec::new())
    }

    /// One published document's PDF bytes.
    async fn efb_doc(&self, _id: &str) -> IpcResult<Vec<u8>> {
        Err(IpcError::unsupported("this build has no document source"))
    }

    /// Puts an aircraft's state (a JSON text) where any signed-in account
    /// can fetch it, and answers the code it is fetched by.
    async fn share_state(&self, _state: &str) -> IpcResult<String> {
        Err(IpcError::unsupported("this build cannot share a state"))
    }

    /// The state another account shared under `code`.
    /// [`IpcErrorCode::ProductUnknown`](infinity_ipc::IpcErrorCode) when
    /// nobody did, or it has expired.
    async fn shared_state(&self, _code: &str) -> IpcResult<String> {
        Err(IpcError::unsupported("this build cannot fetch a state"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadUrl {
    pub url: url::Url,
    pub expires_at: Option<u64>,
}
