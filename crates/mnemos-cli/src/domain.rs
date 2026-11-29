use mnemos_core::{Domain, DomainPolicy, MnemosError, Result};

use crate::cli::{storage_error, to_i64};
use crate::parse::{
    parse_domain, parse_domain_policy, parse_domain_reviews, parse_domains, parse_node_id,
    policy_or_default,
};
use crate::queries::{
    create_domain, create_domain_policy, get_domain_by_name, get_domain_policy, link_in_domain,
    list_domains, list_unsorted_engrams, promote_engram_domain, set_domain_policy_routes,
    set_domain_quarantine,
};
use crate::types::DomainReview;
use crate::{rfc3339_now, Cli};

impl Cli {
    /// Register a domain. `parent` is the optional slug of a parent domain.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Storage`] on query/transport failure and
    /// [`MnemosError::Internal`] when the slug is already registered — a
    /// silent second node would split the domain's policy and quarantine flag.
    pub async fn domain_add(
        &self,
        name: &str,
        description: &str,
        parent: Option<&str>,
    ) -> Result<u64> {
        let response = self
            .send(get_domain_by_name(name.to_string()).map_err(storage_error)?)
            .await?;
        if parse_domain(&response).is_some() {
            return Err(MnemosError::Internal(format!(
                "domain already registered: {name}"
            )));
        }
        let request = create_domain(
            name.to_string(),
            description.to_string(),
            parent.unwrap_or_default().to_string(),
            false,
            rfc3339_now(),
        )
        .map_err(storage_error)?;
        parse_node_id(&self.send(request).await?)
    }

    /// List registered domains, optionally only quarantined ones.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Storage`] on query/transport failure.
    pub async fn domain_list(&self, quarantined_only: bool) -> Result<Vec<Domain>> {
        let response = self.send(list_domains().map_err(storage_error)?).await?;
        Ok(parse_domains(&response)
            .into_iter()
            .filter(|domain| !quarantined_only || domain.quarantine)
            .collect())
    }

    /// Flip a domain's quarantine flag.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Storage`] on query/transport failure.
    pub async fn domain_set_quarantine(&self, name: &str, quarantine: bool) -> Result<()> {
        let request = set_domain_quarantine(name.to_string(), quarantine).map_err(storage_error)?;
        let _ = self.send(request).await?;
        Ok(())
    }

    /// Read a domain's policy, or the documented defaults when it is absent.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Storage`] on query/transport failure.
    pub async fn domain_policy(&self, domain: &str) -> Result<DomainPolicy> {
        let response = self
            .send(get_domain_policy(domain.to_string()).map_err(storage_error)?)
            .await?;
        Ok(policy_or_default(parse_domain_policy(&response), domain))
    }

    /// Store (or update) a domain's routing thresholds.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Storage`] on query/transport failure.
    pub async fn domain_set_policy(
        &self,
        domain: &str,
        tau_route_in: f64,
        tau_route_out: f64,
    ) -> Result<()> {
        if self.domain_policy(domain).await?.id.is_some() {
            let request = set_domain_policy_routes(
                domain.to_string(),
                tau_route_in,
                tau_route_out,
                rfc3339_now(),
            )
            .map_err(storage_error)?;
            let _ = self.send(request).await?;
        } else {
            let policy = self.domain_policy(domain).await?;
            let request = create_domain_policy(
                domain.to_string(),
                policy.tau_relevance,
                policy.tau_abstain,
                tau_route_in,
                tau_route_out,
                rfc3339_now(),
            )
            .map_err(storage_error)?;
            let _ = self.send(request).await?;
        }
        Ok(())
    }

    /// Quarantined engrams awaiting review (`engram domain review`).
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Storage`] on query/transport failure.
    pub async fn domain_review(&self, limit: usize) -> Result<Vec<DomainReview>> {
        let fetch = i64::try_from(limit).unwrap_or(i64::MAX).max(0);
        let response = self.send(list_unsorted_engrams(fetch).map_err(storage_error)?).await?;
        Ok(parse_domain_reviews(&response))
    }

    /// Promote one engram and every incident edge into `to` in one write
    /// batch, then record its `InDomain` edge. Promotion never merges with an
    /// existing concept or domain.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Storage`] on query/transport failure or id
    /// overflow, [`MnemosError::Internal`] if the target is not registered.
    pub async fn domain_promote(&self, engram_id: u64, to: &str) -> Result<()> {
        let registered = self
            .send(get_domain_by_name(to.to_string()).map_err(storage_error)?)
            .await?;
        let domain_id = parse_domain(&registered)
            .and_then(|d| d.id)
            .ok_or_else(|| MnemosError::Internal(format!("domain not registered: {to}")))?;
        let node = to_i64(engram_id, "engram id")?;
        let request = promote_engram_domain(node, to.to_string()).map_err(storage_error)?;
        let _ = self.send(request).await?;
        let domain_node = i64::try_from(domain_id)
            .map_err(|_| MnemosError::Storage(format!("domain id overflow: {domain_id}")))?;
        let request = link_in_domain(node, domain_node).map_err(storage_error)?;
        let _ = self.send(request).await?;
        mnemos_telemetry::global().record(
            "mnemos-cli",
            "domain.promote",
            true,
            &format!("engram_id={engram_id} to={to}"),
        );
        Ok(())
    }
}
