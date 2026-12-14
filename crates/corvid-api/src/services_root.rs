// Root query, mutation and subscription objects for the service layer.
// Included into services.rs.

use corvid_service::replay::RequestSource;
use corvid_service::Error as SvcError;

fn ids(v: &Option<Vec<ID>>) -> Option<Vec<i64>> {
    v.as_ref().map(|v| v.iter().filter_map(|i| i.0.parse().ok()).collect())
}

fn id_list(v: Vec<i64>) -> Vec<ID> {
    v.into_iter().map(gid).collect()
}

#[derive(Default)]
pub struct ServicesQuery;

#[Object]
impl ServicesQuery {
    // ---- scopes ----
    async fn scopes(&self, ctx: &Context<'_>) -> Result<Vec<Scope>> {
        Ok(service(ctx).scopes().await.map_err(svc)?.into_iter().map(Scope).collect())
    }
    async fn scope(&self, ctx: &Context<'_>, id: ID) -> Result<Option<Scope>> {
        Ok(service(ctx).scope(parse_id(&id)?).await.map_err(svc)?.map(Scope))
    }

    // ---- filter presets ----
    async fn filter_presets(&self, ctx: &Context<'_>) -> Result<Vec<FilterPreset>> {
        Ok(service(ctx).filter_presets().await.map_err(svc)?.into_iter().map(FilterPreset).collect())
    }
    async fn filter_preset(&self, ctx: &Context<'_>, id: ID) -> Result<Option<FilterPreset>> {
        let id = parse_id(&id)?;
        Ok(service(ctx).filter_presets().await.map_err(svc)?.into_iter().find(|p| p.id == id).map(FilterPreset))
    }

    // ---- environments ----
    async fn environments(&self, ctx: &Context<'_>) -> Result<Vec<Environment>> {
        Ok(service(ctx).environments().await.map_err(svc)?.into_iter().map(Environment).collect())
    }
    async fn environment(&self, ctx: &Context<'_>, id: ID) -> Result<Option<Environment>> {
        Ok(service(ctx).environment(parse_id(&id)?).await.map_err(svc)?.map(Environment))
    }
    async fn environment_context(&self, ctx: &Context<'_>) -> Result<EnvironmentContext> {
        let (g, s) = service(ctx).environment_context().await.map_err(svc)?;
        Ok(EnvironmentContext { global: g.map(Environment), selected: s.map(Environment) })
    }

    // ---- findings ----
    async fn findings(
        &self,
        ctx: &Context<'_>,
        first: Option<i32>,
        last: Option<i32>,
        after: Option<String>,
        before: Option<String>,
        filter: Option<FilterClauseFindingInput>,
        order: Option<FindingOrderInput>,
    ) -> Result<FindingConnection> {
        let project = project(ctx).await?;
        let args = corvid_store::FindingArgs {
            first: first.map(|n| n as i64),
            last: last.map(|n| n as i64),
            after,
            before,
            reporter: filter.as_ref().and_then(|f| f.reporter.clone()),
            severity: filter.and_then(|f| f.severity),
            order: order.as_ref().map(|o| match o.by {
                FindingOrderBy::Id => corvid_store::FindingOrder::Id,
                FindingOrderBy::Title => corvid_store::FindingOrder::Title,
                FindingOrderBy::Host => corvid_store::FindingOrder::Host,
                FindingOrderBy::Path => corvid_store::FindingOrder::Path,
                FindingOrderBy::Reporter => corvid_store::FindingOrder::Reporter,
                FindingOrderBy::CreatedAt => corvid_store::FindingOrder::CreatedAt,
            }).unwrap_or_default(),
            descending: matches!(order.map(|o| o.ordering), Some(crate::requests::Ordering::Desc)),
            offset: None,
        };
        let page = project.findings(&args).await.map_err(crate::state::db)?;
        Ok(FindingConnection { page, project })
    }
    async fn findings_by_offset(
        &self,
        ctx: &Context<'_>,
        limit: Option<i32>,
        offset: Option<i32>,
        filter: Option<FilterClauseFindingInput>,
    ) -> Result<FindingConnection> {
        let project = project(ctx).await?;
        let args = corvid_store::FindingArgs {
            first: limit.map(|n| n as i64),
            reporter: filter.as_ref().and_then(|f| f.reporter.clone()),
            severity: filter.and_then(|f| f.severity),
            offset: offset.map(|n| n as i64),
            ..Default::default()
        };
        let page = project.findings(&args).await.map_err(crate::state::db)?;
        Ok(FindingConnection { page, project })
    }
    async fn finding(&self, ctx: &Context<'_>, id: ID) -> Result<Option<Finding>> {
        let project = project(ctx).await?;
        Ok(project.finding(parse_id(&id)?).await.map_err(crate::state::db)?.map(|f| Finding(f, project.clone())))
    }
    async fn finding_reporters(&self, ctx: &Context<'_>) -> Result<Vec<String>> {
        project(ctx).await?.finding_reporters().await.map_err(crate::state::db)
    }

    // ---- intercept ----
    async fn intercept_status(&self, ctx: &Context<'_>) -> Result<InterceptStatus> {
        Ok(if service(ctx).intercept_running().await.map_err(svc)? { InterceptStatus::Running } else { InterceptStatus::Paused })
    }
    async fn intercept_entries(
        &self,
        ctx: &Context<'_>,
        _first: Option<i32>,
        _last: Option<i32>,
        _after: Option<String>,
        _before: Option<String>,
        _filter: Option<crate::requests::HttpqlInput>,
        _order: Option<InterceptEntryOrderInput>,
        _scope_id: Option<ID>,
    ) -> Result<InterceptEntryConnection> {
        let svc_ref = service(ctx);
        let project = project(ctx).await?;
        let mut edges = Vec::new();
        for p in svc_ref.intercept.list() {
            if p.kind != corvid_service::intercept::Kind::Request {
                continue;
            }
            let created = corvid_httpql::sql::format_date(&p.created_at);
            let request = Request::held(&p.target, p.raw.clone(), &created, project.clone());
            edges.push(InterceptEntryEdge { cursor: cursor(p.id as i64), node: InterceptEntry { id: p.id as i64, request } });
        }
        let count = count_of(edges.len());
        Ok(InterceptEntryConnection { edges, page_info: empty_page_info(), count })
    }
    async fn intercept_options(&self, ctx: &Context<'_>) -> Result<InterceptOptions> {
        Ok(InterceptOptions::build(&service(ctx).intercept_options().await.map_err(svc)?))
    }
    /// Held messages of one kind.
    async fn intercept_messages(
        &self,
        ctx: &Context<'_>,
        _first: Option<i32>,
        _last: Option<i32>,
        _after: Option<String>,
        _before: Option<String>,
        kind: InterceptKind,
    ) -> Result<InterceptMessageConnection> {
        let edges = held_messages(ctx, kind)
            .await?
            .into_iter()
            .map(|(id, node)| InterceptMessageEdge { cursor: cursor(id), node })
            .collect();
        let nodes: Vec<_> = held_messages(ctx, kind).await?.into_iter().map(|(_, n)| n).collect();
        let count = count_of(nodes.len());
        Ok(InterceptMessageConnection { page_info: empty_page_info(), edges, nodes, count })
    }

    // ---- sitemap ----
    async fn sitemap_root_entries(&self, ctx: &Context<'_>, scope_id: Option<ID>) -> Result<SitemapEntryConnection> {
        let project = project(ctx).await?;
        let scope_id = scope_id.map(|i| parse_id(&i)).transpose()?;
        let entries = service(ctx).sitemap_roots(scope_id).await.map_err(svc)?;
        Ok(sitemap_conn(entries, project))
    }
    async fn sitemap_descendant_entries(&self, ctx: &Context<'_>, parent_id: ID, depth: SitemapDescendantsDepth) -> Result<SitemapEntryConnection> {
        let project = project(ctx).await?;
        let entries = service(ctx).sitemap_children(&parent_id.0, matches!(depth, SitemapDescendantsDepth::All)).await.map_err(svc)?;
        Ok(sitemap_conn(entries, project))
    }
    async fn sitemap_entry(&self, ctx: &Context<'_>, id: ID) -> Result<Option<SitemapEntry>> {
        let project = project(ctx).await?;
        Ok(service(ctx).sitemap_entry(&id.0).await.map_err(svc)?.map(|entry| SitemapEntry { entry, project: project.clone() }))
    }

    // ---- replay ----
    async fn replay_sessions(&self, ctx: &Context<'_>, _first: Option<i32>, _last: Option<i32>, _after: Option<String>, _before: Option<String>) -> Result<ReplaySessionConnection> {
        let s = service(ctx).clone();
        let sessions = s.replay_sessions().await.map_err(svc)?;
        let count = sessions.len();
        let edges = sessions.into_iter().map(|sess| ReplaySessionEdge { cursor: cursor(sess.id), node: to_session(sess, s.clone()) }).collect();
        Ok(ReplaySessionConnection { edges, page_info: empty_page_info(), count: Count { value: count as i32, snapshot: crate::scalars::Snapshot(0) } })
    }
    async fn replay_session(&self, ctx: &Context<'_>, id: ID) -> Result<Option<ReplaySession>> {
        let s = service(ctx).clone();
        Ok(s.replay_session(parse_id(&id)?).await.map_err(svc)?.map(|sess| to_session(sess, s)))
    }
    async fn replay_session_collections(&self, ctx: &Context<'_>, _first: Option<i32>, _last: Option<i32>, _after: Option<String>, _before: Option<String>) -> Result<ReplaySessionCollectionConnection> {
        let s = service(ctx).clone();
        let cols = s.replay_collections().await.map_err(svc)?;
        let count = cols.len();
        let edges = cols.into_iter().map(|c| ReplaySessionCollectionEdge { cursor: cursor(c.id), node: ReplaySessionCollection { collection: c, service: s.clone() } }).collect();
        Ok(ReplaySessionCollectionConnection { edges, page_info: empty_page_info(), count: Count { value: count as i32, snapshot: crate::scalars::Snapshot(0) } })
    }
    async fn replay_session_collection(&self, ctx: &Context<'_>, id: ID) -> Result<Option<ReplaySessionCollection>> {
        let s = service(ctx).clone();
        Ok(s.replay_collections().await.map_err(svc)?.into_iter().find(|c| c.id == parse_id(&id).unwrap_or(-1)).map(|c| ReplaySessionCollection { collection: c, service: s.clone() }))
    }
    async fn replay_entry(&self, ctx: &Context<'_>, id: ID, _session_kind: ReplaySessionKind) -> Result<Option<ReplayEntry>> {
        let project = project(ctx).await?;
        Ok(service(ctx).replay_entry(parse_id(&id)?).await.map_err(svc)?.map(|entry| ReplayEntry::Http(ReplayEntryHttp { entry, project })))
    }

    // ---- tamper ----
    async fn tamper_rule_collections(&self, ctx: &Context<'_>) -> Result<Vec<TamperRuleCollection>> {
        Ok(service(ctx)
            .tamper_collections()
            .await
            .map_err(svc)?
            .into_iter()
            .map(|(collection, rules)| TamperRuleCollection { collection, rules })
            .collect())
    }

    // ---- automate ----
    async fn automate_sessions(&self, ctx: &Context<'_>, _first: Option<i32>, _last: Option<i32>, _after: Option<String>, _before: Option<String>) -> Result<AutomateSessionConnection> {
        let sessions = service(ctx).automate_sessions().await.map_err(svc)?;
        let count = sessions.len();
        let edges = sessions.into_iter().map(|s| AutomateSessionEdge { cursor: cursor(s.id), node: AutomateSession(s) }).collect();
        Ok(AutomateSessionConnection { edges, page_info: empty_page_info(), count: Count { value: count as i32, snapshot: crate::scalars::Snapshot(0) } })
    }
    async fn automate_session(&self, ctx: &Context<'_>, id: ID) -> Result<Option<AutomateSession>> {
        Ok(service(ctx).automate_session(parse_id(&id)?).await.map_err(svc)?.map(AutomateSession))
    }
    async fn automate_entry(&self, ctx: &Context<'_>, id: ID) -> Result<Option<AutomateEntry>> {
        Ok(service(ctx).automate_session(parse_id(&id)?).await.map_err(svc)?.map(AutomateEntry))
    }

    // ---- tasks / workflows / plugins / hosted files / streams ----
    async fn tasks(&self, ctx: &Context<'_>) -> Vec<Task> {
        service(ctx).tasks.list().into_iter().map(|t| Task { id: t.id }).collect()
    }
    async fn workflows(&self, ctx: &Context<'_>) -> Result<Vec<Workflow>> {
        Ok(service(ctx).workflows().await.map_err(svc)?.iter().map(Workflow::from_stored).collect())
    }
    async fn plugin_packages(&self, ctx: &Context<'_>) -> Result<Vec<PluginPackage>> {
        let s = service(ctx);
        let packages = s.plugin_packages().await.map_err(svc)?;
        let mut out = Vec::with_capacity(packages.len());
        for pkg in &packages {
            let plugins = s.package_plugins(pkg.id).await.map_err(svc)?;
            out.push(PluginPackage::build(pkg, plugins));
        }
        Ok(out)
    }
    async fn plugin_package(&self, ctx: &Context<'_>, id: ID) -> Result<Option<PluginPackage>> {
        let s = service(ctx);
        let Some(pkg) = s.plugin_package(parse_id(&id)?).await.map_err(svc)? else { return Ok(None) };
        let plugins = s.package_plugins(pkg.id).await.map_err(svc)?;
        Ok(Some(PluginPackage::build(&pkg, plugins)))
    }
    async fn upstream_proxies_http(&self, ctx: &Context<'_>) -> Result<Vec<UpstreamProxyHttp>> {
        let rows = service(ctx).upstream_proxies().await.map_err(svc)?;
        Ok(rows.iter().filter(|r| r.kind == "http").map(UpstreamProxyHttp::from_row).collect())
    }
    async fn upstream_proxies_socks(&self, ctx: &Context<'_>) -> Result<Vec<UpstreamProxySocks>> {
        let rows = service(ctx).upstream_proxies().await.map_err(svc)?;
        Ok(rows.iter().filter(|r| r.kind == "socks5").map(UpstreamProxySocks::from_row).collect())
    }
    async fn invisible_proxy(&self, ctx: &Context<'_>) -> Result<InvisibleProxy> {
        let svc_ref = service(ctx);
        let cfg = svc_ref.invisible_proxy_config().await.map_err(svc)?;
        Ok(InvisibleProxy::build(&cfg, svc_ref.invisible_proxy_running()))
    }
    async fn ai_config(&self, ctx: &Context<'_>) -> Result<AiClientConfig> {
        let cfg = service(ctx).ai_config().await.map_err(svc)?;
        Ok(AiClientConfig::build(&cfg))
    }
    /// Provider presets (`openai`, `anthropic`, `ollama`) with their default base URL and model.
    async fn ai_provider_presets(&self) -> Vec<AiProviderPreset> {
        corvid_service::ai::PRESETS.iter().map(|(p, b, m)| AiProviderPreset { provider: p.to_string(), base_url: b.to_string(), model: m.to_string() }).collect()
    }
    /// Models offered by the configured endpoint, or by `provider`/`baseUrl` when given
    /// (the stored key is only used if the host is unchanged).
    async fn ai_models(&self, ctx: &Context<'_>, provider: Option<String>, #[graphql(name = "baseUrl")] base_url: Option<String>) -> Result<Vec<String>> {
        let svc_ref = service(ctx);
        let mut cfg = svc_ref.ai_config().await.map_err(svc)?;
        if provider.is_some() || base_url.is_some() {
            let current = cfg.clone();
            if let Some(p) = provider {
                cfg.provider = p;
            }
            if let Some(b) = base_url {
                cfg.api_key = corvid_service::ai::carry_api_key(&current, &b, None);
                cfg.base_url = b;
            }
        }
        svc_ref.ai_models_for(&cfg).await.map_err(svc)
    }
    /// Token usage of the current project.
    async fn ai_usage(&self, ctx: &Context<'_>) -> Result<AiUsage> {
        let t = service(ctx).ai_usage().await.map_err(svc)?;
        Ok(AiUsage::build(&t))
    }
    /// Saved conversations, newest first (without messages).
    async fn ai_conversations(&self, ctx: &Context<'_>) -> Result<Vec<AiConversation>> {
        let rows = service(ctx).ai_conversations().await.map_err(svc)?;
        Ok(rows.iter().map(|c| AiConversation::build(c, &[])).collect())
    }
    async fn ai_conversation(&self, ctx: &Context<'_>, id: ID) -> Result<Option<AiConversation>> {
        let c = service(ctx).ai_conversation(parse_id(&id)?).await.map_err(svc)?;
        Ok(c.map(|c| AiConversation::build(&c.info, &c.messages)))
    }
    /// The findings report in Markdown, without a model (all visible findings when `findingIds` is null).
    async fn findings_report_markdown(&self, ctx: &Context<'_>, #[graphql(name = "findingIds")] finding_ids: Option<Vec<ID>>) -> Result<String> {
        let ids = finding_ids.map(|v| v.iter().map(parse_id).collect::<Result<Vec<_>>>()).transpose()?;
        service(ctx).findings_report(ids.as_deref()).await.map_err(svc)
    }
    async fn dns_overrides(&self, ctx: &Context<'_>) -> Result<DnsOverrides> {
        let cfg = service(ctx).dns_overrides().await.map_err(svc)?;
        Ok(DnsOverrides::build(&cfg))
    }
    async fn oob_client(&self, ctx: &Context<'_>) -> Result<OobClientConfig> {
        let svc_ref = service(ctx);
        let cfg = svc_ref.oob_config().await.map_err(svc)?;
        Ok(OobClientConfig::build(&cfg, svc_ref.oob_running()))
    }
    async fn oob_interactions(&self, ctx: &Context<'_>, correlation: Option<String>, first: Option<i32>) -> Result<Vec<OobInteraction>> {
        let limit = first.unwrap_or(100).clamp(1, 1000) as i64;
        let rows = service(ctx).oob_interactions(correlation.as_deref(), limit).await.map_err(svc)?;
        Ok(rows.iter().map(OobInteraction::from_row).collect())
    }
    async fn hosted_files(&self, ctx: &Context<'_>) -> Result<Vec<HostedFile>> {
        Ok(service(ctx).hosted_files().await.map_err(svc)?.iter().map(HostedFile::from_row).collect())
    }
    async fn streams(
        &self,
        ctx: &Context<'_>,
        first: Option<i32>,
        last: Option<i32>,
        after: Option<String>,
        before: Option<String>,
        _filter: Option<StreamQlFilterInput>,
        _order: Option<StreamOrderInput>,
        _scope_id: Option<ID>,
    ) -> Result<StreamConnection> {
        let project = project(ctx).await?;
        let args = corvid_store::PageArgs { first: first.map(i64::from), last: last.map(i64::from), after, before, filter: None };
        let page = project.streams(&args).await.map_err(crate::state::db)?;
        let edges = page
            .items
            .iter()
            .map(|(c, r)| StreamEdge { node: Stream::from_row(r), cursor: c.clone() })
            .collect();
        Ok(StreamConnection {
            edges,
            page_info: PageInfo {
                has_previous_page: page.has_previous_page,
                has_next_page: page.has_next_page,
                start_cursor: page.start_cursor(),
                end_cursor: page.end_cursor(),
            },
        })
    }
    async fn stream_ws_messages(
        &self,
        ctx: &Context<'_>,
        stream_id: ID,
        first: Option<i32>,
        last: Option<i32>,
        after: Option<String>,
        before: Option<String>,
        _order: Option<StreamWsMessageOrderInput>,
    ) -> Result<StreamWsMessageConnection> {
        let project = project(ctx).await?;
        let sid = parse_id(&stream_id)?;
        let args = corvid_store::PageArgs { first: first.map(i64::from), last: last.map(i64::from), after, before, filter: None };
        let page = project.stream_messages(sid, &args).await.map_err(crate::state::db)?;
        let mut edges = Vec::with_capacity(page.items.len());
        for (c, r) in &page.items {
            let raw = project.raw(r.raw_id).await.map_err(crate::state::db)?;
            let head = StreamWsMessageEdit::from_row(r, raw);
            edges.push(StreamWsMessageEdge {
                node: StreamWsMessage { id: ID(r.id.to_string()), head },
                cursor: c.clone(),
            });
        }
        Ok(StreamWsMessageConnection {
            edges,
            page_info: PageInfo {
                has_previous_page: page.has_previous_page,
                has_next_page: page.has_next_page,
                start_cursor: page.start_cursor(),
                end_cursor: page.end_cursor(),
            },
        })
    }
}

fn sitemap_conn(entries: Vec<corvid_service::sitemap::Entry>, project: Arc<corvid_store::Project>) -> SitemapEntryConnection {
    let edges = entries
        .into_iter()
        .map(|entry| {
            let c = corvid_store::Cursor::from_id(0).encode();
            SitemapEntryEdge { cursor: c, node: SitemapEntry { entry, project: project.clone() } }
        })
        .collect::<Vec<_>>();
    let count = edges.len() as i32;
    SitemapEntryConnection { edges, page_info: empty_page_info(), count: Count { value: count, snapshot: crate::scalars::Snapshot(0) } }
}

#[derive(Default)]
pub struct ServicesMutation;

#[Object]
impl ServicesMutation {
    // ---- scopes ----
    async fn create_scope(&self, ctx: &Context<'_>, input: CreateScopeInput) -> Result<CreateScopePayload> {
        let scope = to_model_scope(input.name, input.allowlist, input.denylist);
        match service(ctx).save_scope(None, scope).await {
            Ok(s) => Ok(CreateScopePayload { scope: Some(Scope(s)), error: None }),
            Err(SvcError::Invalid(_)) => Ok(CreateScopePayload { scope: None, error: Some(CreateScopeError::InvalidGlobTermsUserError(InvalidGlobTermsUserError { terms: Vec::new(), code: "INVALID_GLOB_TERMS".into() })) }),
            Err(e) => Err(svc(e)),
        }
    }
    async fn update_scope(&self, ctx: &Context<'_>, id: ID, input: UpdateScopeInput) -> Result<UpdateScopePayload> {
        let scope = to_model_scope(input.name, input.allowlist, input.denylist);
        match service(ctx).save_scope(Some(parse_id(&id)?), scope).await {
            Ok(s) => Ok(UpdateScopePayload { scope: Some(Scope(s)), error: None }),
            Err(SvcError::Invalid(_)) => Ok(UpdateScopePayload { scope: None, error: Some(CreateScopeError::InvalidGlobTermsUserError(InvalidGlobTermsUserError { terms: Vec::new(), code: "INVALID_GLOB_TERMS".into() })) }),
            Err(e) => Err(svc(e)),
        }
    }
    async fn rename_scope(&self, ctx: &Context<'_>, id: ID, name: String) -> Result<RenameScopePayload> {
        Ok(RenameScopePayload { scope: Scope(service(ctx).rename_scope(parse_id(&id)?, &name).await.map_err(svc)?) })
    }
    async fn delete_scope(&self, ctx: &Context<'_>, id: ID) -> Result<DeleteScopePayload> {
        service(ctx).delete_scope(parse_id(&id)?).await.map_err(svc)?;
        Ok(DeleteScopePayload { deleted_id: id })
    }

    // ---- filter presets ----
    async fn create_filter_preset(&self, ctx: &Context<'_>, input: CreateFilterPresetInput) -> Result<CreateFilterPresetPayload> {
        let (clause, kind) = input.clause.parts();
        let f = model::FilterPreset { name: input.name, alias: input.alias, clause, kind, global: input.global };
        match service(ctx).save_filter_preset(None, f).await {
            Ok(f) => Ok(CreateFilterPresetPayload { filter: Some(FilterPreset(f)), error: None }),
            Err(SvcError::NameTaken(name)) => Ok(CreateFilterPresetPayload { filter: None, error: Some(CreateFilterPresetError::NameTakenUserError(crate::errors::NameTakenUserError { name, code: "NAME_TAKEN".into() })) }),
            Err(SvcError::AliasTaken(alias)) => Ok(CreateFilterPresetPayload { filter: None, error: Some(CreateFilterPresetError::AliasTakenUserError(AliasTakenUserError { alias, code: "ALIAS_TAKEN".into() })) }),
            Err(e) => Err(svc(e)),
        }
    }
    async fn update_filter_preset(&self, ctx: &Context<'_>, id: ID, input: CreateFilterPresetInput) -> Result<CreateFilterPresetPayload> {
        let (clause, kind) = input.clause.parts();
        let f = model::FilterPreset { name: input.name, alias: input.alias, clause, kind, global: input.global };
        match service(ctx).save_filter_preset(Some(parse_id(&id)?), f).await {
            Ok(f) => Ok(CreateFilterPresetPayload { filter: Some(FilterPreset(f)), error: None }),
            Err(e) => Err(svc(e)),
        }
    }
    async fn delete_filter_preset(&self, ctx: &Context<'_>, id: ID) -> Result<DeleteFilterPresetPayload> {
        service(ctx).delete_filter_preset(parse_id(&id)?).await.map_err(svc)?;
        Ok(DeleteFilterPresetPayload { deleted_id: Some(id) })
    }

    // ---- environments ----
    async fn create_environment(&self, ctx: &Context<'_>, input: CreateEnvironmentInput) -> Result<CreateEnvironmentPayload> {
        let vars = input.variables.into_iter().map(|v| v.to_model()).collect();
        match service(ctx).create_environment(&input.name, vars).await {
            Ok(e) => Ok(CreateEnvironmentPayload { environment: Some(Environment(e)), error: None }),
            Err(SvcError::NameTaken(name)) => Ok(CreateEnvironmentPayload { environment: None, error: Some(CreateEnvironmentError::NameTakenUserError(crate::errors::NameTakenUserError { name, code: "NAME_TAKEN".into() })) }),
            Err(e) => Err(svc(e)),
        }
    }
    async fn update_environment(&self, ctx: &Context<'_>, id: ID, input: UpdateEnvironmentInput) -> Result<UpdateEnvironmentPayload> {
        let vars = input.variables.into_iter().map(|v| v.to_model()).collect();
        match service(ctx).update_environment(parse_id(&id)?, &input.name, input.version, vars).await {
            Ok(e) => Ok(UpdateEnvironmentPayload { environment: Some(Environment(e)), error: None }),
            Err(e) => Err(svc(e)),
        }
    }
    async fn delete_environment(&self, ctx: &Context<'_>, id: ID) -> Result<DeleteEnvironmentPayload> {
        match service(ctx).delete_environment(parse_id(&id)?).await {
            Ok(()) => Ok(DeleteEnvironmentPayload { deleted_id: Some(id), error: None }),
            Err(SvcError::UnknownId(uid)) => Ok(DeleteEnvironmentPayload { deleted_id: None, error: Some(DeleteEnvironmentError::UnknownIdUserError(crate::errors::unknown_id(uid))) }),
            Err(SvcError::Invalid(m)) => Ok(DeleteEnvironmentPayload { deleted_id: None, error: Some(DeleteEnvironmentError::OtherUserError(crate::errors::other(&m))) }),
            Err(e) => Err(svc(e)),
        }
    }
    async fn select_environment(&self, ctx: &Context<'_>, id: Option<ID>) -> Result<SelectEnvironmentPayload> {
        let id = id.map(|i| parse_id(&i)).transpose()?;
        match service(ctx).select_environment(id).await {
            Ok(e) => Ok(SelectEnvironmentPayload { environment: e.map(Environment), error: None }),
            Err(SvcError::UnknownId(uid)) => Ok(SelectEnvironmentPayload { environment: None, error: Some(DeleteEnvironmentError::UnknownIdUserError(crate::errors::unknown_id(uid))) }),
            Err(e) => Err(svc(e)),
        }
    }

    // ---- findings ----
    async fn create_finding(&self, ctx: &Context<'_>, request_id: ID, input: CreateFindingInput) -> Result<CreateFindingPayload> {
        let project = project(ctx).await?;
        let f = corvid_store::NewFinding { request_id: parse_id(&request_id)?, title: input.title, description: input.description, reporter: input.reporter, dedupe_key: input.dedupe_key };
        match service(ctx).create_finding(f).await {
            Ok(Some(row)) => Ok(CreateFindingPayload { finding: Some(Finding(row, project)), error: None }),
            Ok(None) => Ok(CreateFindingPayload { finding: None, error: Some(CreateFindingError::OtherUserError(crate::errors::other("DUPLICATE"))) }),
            Err(SvcError::UnknownId(uid)) => Ok(CreateFindingPayload { finding: None, error: Some(CreateFindingError::UnknownIdUserError(crate::errors::unknown_id(uid))) }),
            Err(e) => Err(svc(e)),
        }
    }
    async fn delete_findings(&self, ctx: &Context<'_>, input: DeleteFindingsInput) -> Result<DeleteFindingsPayload> {
        let deleted = service(ctx).delete_findings(ids(&input.ids).as_deref(), input.reporter.as_deref()).await.map_err(svc)?;
        Ok(DeleteFindingsPayload { deleted_ids: Some(id_list(deleted)) })
    }
    async fn hide_findings(&self, ctx: &Context<'_>, input: DeleteFindingsInput) -> Result<HideFindingsPayload> {
        let project = project(ctx).await?;
        let hidden = service(ctx).hide_findings(ids(&input.ids).as_deref(), input.reporter.as_deref()).await.map_err(svc)?;
        Ok(HideFindingsPayload { findings: Some(hidden.into_iter().map(|f| Finding(f, project.clone())).collect()) })
    }
    async fn update_finding(&self, ctx: &Context<'_>, id: ID, input: UpdateFindingInput) -> Result<UpdateFindingPayload> {
        let project = project(ctx).await?;
        let f = service(ctx).update_finding(parse_id(&id)?, input.title.as_deref(), input.description.as_deref(), input.hidden).await.map_err(svc)?;
        Ok(UpdateFindingPayload { finding: f.map(|f| Finding(f, project)) })
    }
    async fn update_finding_triage(&self, ctx: &Context<'_>, id: ID, severity: Option<String>, status: Option<String>) -> Result<UpdateFindingPayload> {
        let project = project(ctx).await?;
        let f = service(ctx).set_finding_triage(parse_id(&id)?, severity.as_deref(), status.as_deref()).await.map_err(svc)?;
        Ok(UpdateFindingPayload { finding: f.map(|f| Finding(f, project)) })
    }
    /// Export requests (optionally narrowed by an HTTPQL filter) as HAR 1.2 JSON.
    async fn export_har(&self, ctx: &Context<'_>, filter: Option<String>) -> Result<ExportHarPayload> {
        let (content, count) = service(ctx).export_har(filter.as_deref(), None).await.map_err(svc)?;
        Ok(ExportHarPayload { filename: "corvid.har".into(), content, count: count as i32 })
    }
    /// Import a HAR file into the project history.
    async fn import_har(&self, ctx: &Context<'_>, file: async_graphql::Upload) -> Result<ImportHarPayload> {
        let mut content = file.value(ctx)?.content;
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(&mut content, &mut bytes).map_err(|e| async_graphql::Error::new(e.to_string()))?;
        let imported = service(ctx).import_har(&bytes).await.map_err(svc)?;
        Ok(ImportHarPayload { imported: imported as i32 })
    }
    async fn export_findings(&self, _ctx: &Context<'_>, _input: ExportFindingsInput) -> Result<ExportFindingsPayload> {
        Ok(ExportFindingsPayload { export: Some(DataExportOnDemand { id: gid(0) }), error: None })
    }

    // ---- intercept ----
    async fn pause_intercept(&self, ctx: &Context<'_>) -> Result<PauseInterceptPayload> {
        service(ctx).set_intercept_running(false).await.map_err(svc)?;
        Ok(PauseInterceptPayload { status: InterceptStatus::Paused })
    }
    async fn resume_intercept(&self, ctx: &Context<'_>) -> Result<PauseInterceptPayload> {
        service(ctx).set_intercept_running(true).await.map_err(svc)?;
        Ok(PauseInterceptPayload { status: InterceptStatus::Running })
    }
    async fn forward_intercept_message(&self, ctx: &Context<'_>, id: ID, input: Option<ForwardInterceptMessageInput>) -> Result<ForwardInterceptMessagePayload> {
        let pid: u64 = id.0.parse().map_err(|_| async_graphql::Error::new("invalid id"))?;
        let (raw, ucl) = match input {
            Some(i) => match (i.request, i.response, i.stream_ws) {
                (Some(r), _, _) => (Some(r.update_raw.0), r.update_content_length),
                (_, Some(r), _) => (Some(r.update_raw.0), r.update_content_length),
                (_, _, Some(w)) => (Some(w.update_raw.0), false),
                _ => (None, true),
            },
            None => (None, true),
        };
        let ok = service(ctx).forward_intercept(pid, raw, ucl);
        Ok(ForwardInterceptMessagePayload { forwarded_id: ok.then_some(id) })
    }
    async fn set_intercept_options(&self, ctx: &Context<'_>, input: InterceptOptionsInput) -> Result<SetInterceptOptionsPayload> {
        let o = service(ctx).set_intercept_options(input.into_model()?).await.map_err(svc)?;
        Ok(SetInterceptOptionsPayload { options: InterceptOptions::build(&o) })
    }
    async fn drop_intercept_message(&self, ctx: &Context<'_>, id: ID) -> Result<DropInterceptMessagePayload> {
        let pid: u64 = id.0.parse().map_err(|_| async_graphql::Error::new("invalid id"))?;
        let ok = service(ctx).drop_intercept(pid);
        Ok(DropInterceptMessagePayload { dropped_id: ok.then_some(id) })
    }

    // ---- replay ----
    async fn create_replay_session(&self, ctx: &Context<'_>, input: CreateReplaySessionInput) -> Result<CreateReplaySessionPayload> {
        let s = service(ctx).clone();
        let source = match input.request_source {
            Some(rs) => match (rs.id, rs.raw) {
                (Some(id), _) => RequestSource::History(parse_id(&id)?),
                (_, Some(raw)) => RequestSource::Raw { raw: raw.raw.0, connection: raw.connection_info.to_model() },
                _ => RequestSource::Empty,
            },
            None => RequestSource::Empty,
        };
        let collection_id = input.collection_id.map(|i| parse_id(&i)).transpose()?;
        let settings = input.settings.and_then(|s| s.http).map(|h| model::ReplaySettings { update_content_length: h.update_content_length, connection_close: h.connection_close, follow_redirects: false });
        let sess = s.create_replay_session(source, collection_id, settings).await.map_err(svc)?;
        Ok(CreateReplaySessionPayload { session: Some(to_session(sess, s)) })
    }
    async fn create_replay_session_collection(&self, ctx: &Context<'_>, input: CreateReplaySessionCollectionInput) -> Result<CreateReplaySessionCollectionPayload> {
        let s = service(ctx).clone();
        let c = s.create_replay_collection(&input.name).await.map_err(svc)?;
        Ok(CreateReplaySessionCollectionPayload { collection: Some(ReplaySessionCollection { collection: c, service: s }) })
    }
    async fn rename_replay_session_collection(&self, ctx: &Context<'_>, id: ID, name: String) -> Result<RenameReplaySessionCollectionPayload> {
        let s = service(ctx).clone();
        let c = s.rename_replay_collection(parse_id(&id)?, &name).await.map_err(svc)?;
        Ok(RenameReplaySessionCollectionPayload { collection: Some(ReplaySessionCollection { collection: c, service: s }) })
    }
    async fn delete_replay_session_collection(&self, ctx: &Context<'_>, id: ID) -> Result<DeleteReplaySessionCollectionPayload> {
        service(ctx).delete_replay_collection(parse_id(&id)?).await.map_err(svc)?;
        Ok(DeleteReplaySessionCollectionPayload { deleted_id: Some(id) })
    }
    async fn rename_replay_session(&self, ctx: &Context<'_>, id: ID, name: String) -> Result<RenameReplaySessionPayload> {
        let s = service(ctx).clone();
        let sess = s.rename_replay_session(parse_id(&id)?, &name).await.map_err(svc)?;
        Ok(RenameReplaySessionPayload { session: Some(to_session(sess, s)) })
    }
    async fn move_replay_session(&self, ctx: &Context<'_>, id: ID, collection_id: ID) -> Result<MoveReplaySessionPayload> {
        let s = service(ctx).clone();
        let sess = s.move_replay_session(parse_id(&id)?, parse_id(&collection_id)?).await.map_err(svc)?;
        Ok(MoveReplaySessionPayload { session: Some(to_session(sess, s)) })
    }
    async fn delete_replay_sessions(&self, ctx: &Context<'_>, ids: Vec<ID>) -> Result<DeleteReplaySessionsPayload> {
        let want: Vec<i64> = ids.iter().filter_map(|i| i.0.parse().ok()).collect();
        let deleted = service(ctx).delete_replay_sessions(&want).await.map_err(svc)?;
        Ok(DeleteReplaySessionsPayload { deleted_ids: Some(id_list(deleted)) })
    }
    async fn update_replay_entry_draft(&self, ctx: &Context<'_>, id: ID, input: UpdateReplayEntryDraftInput) -> Result<UpdateReplayEntryDraftPayload> {
        let project = project(ctx).await?;
        let Some(http) = input.http else { return Ok(UpdateReplayEntryDraftPayload { entry: None }) };
        let entry = service(ctx).update_replay_draft(parse_id(&id)?, http.raw.0, http.connection.to_model()).await.map_err(svc)?;
        Ok(UpdateReplayEntryDraftPayload { entry: Some(ReplayEntry::Http(ReplayEntryHttp { entry, project })) })
    }
    async fn start_replay_task(&self, ctx: &Context<'_>, session_id: ID) -> Result<StartReplayTaskPayload> {
        match service(ctx).send_replay(parse_id(&session_id)?).await {
            Ok(entry) => Ok(StartReplayTaskPayload { task: Some(ReplayTask { id: entry.id }), error: None }),
            Err(SvcError::UnknownId(uid)) => Ok(StartReplayTaskPayload { task: None, error: Some(StartReplayTaskError::UnknownIdUserError(crate::errors::unknown_id(uid))) }),
            Err(e) => Err(svc(e)),
        }
    }

    // ---- tamper ----
    async fn create_tamper_rule(&self, ctx: &Context<'_>, input: CreateTamperRuleInput) -> Result<CreateTamperRulePayload> {
        let (section, operation) = input.section.to_model()?;
        let rule = model::TamperRule {
            collection_id: parse_id(&input.collection_id)?,
            name: input.name,
            section,
            operation,
            condition: input.condition.map(|c| c.parts().0),
            sources: source_strings(&input.sources),
            enabled: true,
            rank: 0,
        };
        match service(ctx).save_tamper_rule(None, rule).await {
            Ok(r) => Ok(CreateTamperRulePayload { rule: Some(TamperRule(r)), error: None }),
            Err(SvcError::Tamper(e)) => Ok(CreateTamperRulePayload { rule: None, error: Some(CreateTamperRuleError::InvalidRegexUserError(InvalidRegexUserError { code: e.to_string() })) }),
            Err(e) => Err(svc(e)),
        }
    }
    async fn update_tamper_rule(&self, ctx: &Context<'_>, id: ID, input: UpdateTamperRuleInput) -> Result<CreateTamperRulePayload> {
        let (section, operation) = input.section.to_model()?;
        let existing = service(ctx).tamper_rule(parse_id(&id)?).await.map_err(svc)?.ok_or_else(|| async_graphql::Error::new("unknown rule"))?;
        let rule = model::TamperRule {
            collection_id: existing.collection_id,
            name: input.name,
            section,
            operation,
            condition: input.condition.map(|c| c.parts().0),
            sources: source_strings(&input.sources),
            enabled: existing.enabled,
            rank: existing.rank,
        };
        match service(ctx).save_tamper_rule(Some(parse_id(&id)?), rule).await {
            Ok(r) => Ok(CreateTamperRulePayload { rule: Some(TamperRule(r)), error: None }),
            Err(e) => Err(svc(e)),
        }
    }
    async fn toggle_tamper_rule(&self, ctx: &Context<'_>, id: ID, enabled: bool) -> Result<ToggleTamperRulePayload> {
        let r = service(ctx).toggle_tamper_rule(parse_id(&id)?, enabled).await.map_err(svc)?;
        Ok(ToggleTamperRulePayload { rule: Some(TamperRule(r)), error: None })
    }
    async fn delete_tamper_rule(&self, ctx: &Context<'_>, id: ID) -> Result<DeleteTamperRulePayload> {
        service(ctx).delete_tamper_rule(parse_id(&id)?).await.map_err(svc)?;
        Ok(DeleteTamperRulePayload { deleted_id: Some(id) })
    }
    async fn create_tamper_rule_collection(&self, ctx: &Context<'_>, input: CreateReplaySessionCollectionInput) -> Result<CreateTamperRuleCollectionPayload> {
        let c = service(ctx).save_tamper_collection(None, &input.name).await.map_err(svc)?;
        Ok(CreateTamperRuleCollectionPayload { collection: Some(TamperRuleCollection { collection: c, rules: Vec::new() }) })
    }
    async fn delete_tamper_rule_collection(&self, ctx: &Context<'_>, id: ID) -> Result<DeleteTamperRuleCollectionPayload> {
        service(ctx).delete_tamper_collection(parse_id(&id)?).await.map_err(svc)?;
        Ok(DeleteTamperRuleCollectionPayload { deleted_id: Some(id) })
    }
    async fn test_tamper_rule(&self, _ctx: &Context<'_>, input: TestTamperRuleInput) -> Result<TestTamperRulePayload> {
        let (section, operation) = input.section.to_model()?;
        match corvid_service::tamper::apply(&input.raw.0, section, &operation) {
            Ok(out) => Ok(TestTamperRulePayload { raw: Some(Blob(out.unwrap_or(input.raw.0))), error: None }),
            Err(e) => Ok(TestTamperRulePayload { raw: None, error: Some(CreateTamperRuleError::InvalidRegexUserError(InvalidRegexUserError { code: e.to_string() })) }),
        }
    }

    // ---- automate ----
    async fn start_automate_task(&self, ctx: &Context<'_>, automate_session_id: ID) -> Result<StartAutomateTaskPayload> {
        let s = service(ctx).clone();
        let id = s.start_automate(parse_id(&automate_session_id)?).await.map_err(svc)?;
        Ok(StartAutomateTaskPayload { automate_task: Some(AutomateTask { id }) })
    }
    async fn pause_automate_task(&self, _ctx: &Context<'_>, id: ID) -> Result<PauseAutomateTaskPayload> {
        Ok(PauseAutomateTaskPayload { automate_task: Some(AutomateTask { id: parse_id(&id)? }) })
    }
    async fn resume_automate_task(&self, _ctx: &Context<'_>, id: ID) -> Result<ResumeAutomateTaskPayload> {
        Ok(ResumeAutomateTaskPayload { automate_task: Some(AutomateTask { id: parse_id(&id)? }) })
    }
    async fn cancel_automate_task(&self, ctx: &Context<'_>, id: ID) -> Result<CancelAutomateTaskPayload> {
        let ok = service(ctx).tasks.cancel(parse_id(&id)?);
        Ok(CancelAutomateTaskPayload { cancelled_id: ok.then_some(id) })
    }

    // ---- tasks / workflows ----
    async fn cancel_task(&self, ctx: &Context<'_>, id: ID) -> Result<CancelTaskPayload> {
        let ok = service(ctx).tasks.cancel(parse_id(&id)?);
        Ok(CancelTaskPayload { cancelled_id: ok.then_some(id), error: None })
    }
    async fn toggle_workflow(&self, ctx: &Context<'_>, id: ID, enabled: bool) -> Result<ToggleWorkflowPayload> {
        match service(ctx).toggle_workflow(parse_id(&id)?, enabled).await {
            Ok(s) => Ok(ToggleWorkflowPayload { workflow: Some(Workflow::from_stored(&s)), error: None }),
            Err(SvcError::UnknownId(_)) => Ok(ToggleWorkflowPayload {
                workflow: None,
                error: Some(ToggleWorkflowError::UnknownIdUserError(crate::errors::unknown_id(id.to_string()))),
            }),
            Err(e) => Err(svc(e)),
        }
    }
    async fn run_active_workflow(&self, ctx: &Context<'_>, id: ID, input: RunActiveWorkflowInput) -> Result<RunActiveWorkflowPayload> {
        let svc_ = service(ctx);
        let unknown = |uid: String| Ok(RunActiveWorkflowPayload { task: None, error: Some(RunActiveWorkflowError::UnknownIdUserError(crate::errors::unknown_id(uid))) });
        let (wid, rid) = (parse_id(&id)?, parse_id(&input.request_id)?);
        match svc_.run_active_workflow(wid, rid).await {
            Ok(Ok(task_id)) => {
                let wf = svc_.workflow(wid).await.map_err(svc)?.ok_or_else(|| async_graphql::Error::new("workflow vanished"))?;
                let created_at = svc_.tasks.list().into_iter().find(|t| t.id == task_id).map(|t| t.created_at).unwrap_or_else(chrono::Utc::now);
                Ok(RunActiveWorkflowPayload { task: Some(WorkflowTask::new(task_id, created_at, Workflow::from_stored(&wf))), error: None })
            }
            Ok(Err(msg)) => Ok(RunActiveWorkflowPayload { task: None, error: Some(RunActiveWorkflowError::OtherUserError(crate::errors::other(&msg))) }),
            Err(SvcError::UnknownId(uid)) => unknown(uid),
            Err(e) => Err(svc(e)),
        }
    }
    async fn run_convert_workflow(&self, ctx: &Context<'_>, id: ID, input: Blob) -> Result<RunConvertWorkflowPayload> {
        match service(ctx).run_convert_workflow(parse_id(&id)?, &input.0).await {
            Ok(Ok(out)) => Ok(RunConvertWorkflowPayload { output: Some(Blob(out)), error: None }),
            Ok(Err(msg)) => Ok(RunConvertWorkflowPayload { output: None, error: Some(RunActiveWorkflowError::OtherUserError(crate::errors::other(&msg))) }),
            Err(SvcError::UnknownId(_)) => Ok(RunConvertWorkflowPayload {
                output: None,
                error: Some(RunActiveWorkflowError::UnknownIdUserError(crate::errors::unknown_id(id.to_string()))),
            }),
            Err(e) => Err(svc(e)),
        }
    }

    // ---- hosted files ----
    async fn upload_hosted_file(&self, ctx: &Context<'_>, input: UploadHostedFileInput) -> Result<UploadHostedFilePayload> {
        let mut content = input.file.value(ctx)?.content;
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(&mut content, &mut bytes).map_err(|e| async_graphql::Error::new(e.to_string()))?;
        let row = service(ctx).create_hosted_file(&input.name, &bytes).await.map_err(svc)?;
        Ok(UploadHostedFilePayload { hosted_file: Some(HostedFile::from_row(&row)) })
    }
    async fn rename_hosted_file(&self, ctx: &Context<'_>, id: ID, name: String) -> Result<RenameHostedFilePayload> {
        let row = service(ctx).rename_hosted_file(parse_id(&id)?, &name).await.map_err(svc)?;
        Ok(RenameHostedFilePayload { hosted_file: row.as_ref().map(HostedFile::from_row) })
    }
    async fn delete_hosted_file(&self, ctx: &Context<'_>, id: ID) -> Result<DeleteHostedFilePayload> {
        let removed = service(ctx).delete_hosted_file(parse_id(&id)?).await.map_err(svc)?;
        Ok(DeleteHostedFilePayload { deleted_id: removed.then_some(id) })
    }

    // ---- workflows ----
    // Our clean-room definition is `{ "name", "kind": CONVERT|PASSIVE|ACTIVE, "dsl": "<steps>" }`.
    async fn create_workflow(&self, ctx: &Context<'_>, input: CreateWorkflowInput) -> Result<CreateWorkflowPayload> {
        let def = &input.definition.0;
        let name = def.get("name").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
        if name.is_empty() {
            return Ok(CreateWorkflowPayload { workflow: None, error: Some(crate::errors::other("INVALID_WORKFLOW")) });
        }
        let kind = match def.get("kind").and_then(|v| v.as_str()).unwrap_or("CONVERT") {
            "PASSIVE" => corvid_service::model::WorkflowKind::Passive,
            "ACTIVE" => corvid_service::model::WorkflowKind::Active,
            _ => corvid_service::model::WorkflowKind::Convert,
        };
        let dsl = def.get("dsl").and_then(|v| v.as_str()).unwrap_or("");
        let steps = match corvid_service::workflow::parse_steps(dsl) {
            Ok(s) => s,
            Err(_) => return Ok(CreateWorkflowPayload { workflow: None, error: Some(crate::errors::other("INVALID_WORKFLOW")) }),
        };
        let wf = corvid_service::model::Workflow { name, kind, enabled: true, steps };
        let s = match service(ctx).save_workflow(None, wf).await {
            Ok(s) => s,
            Err(SvcError::Invalid(_)) => return Ok(CreateWorkflowPayload { workflow: None, error: Some(crate::errors::other("INVALID_WORKFLOW")) }),
            Err(e) => return Err(svc(e)),
        };
        Ok(CreateWorkflowPayload { workflow: Some(Workflow::from_stored(&s)), error: None })
    }
    async fn rename_workflow(&self, ctx: &Context<'_>, id: ID, name: String) -> Result<RenameWorkflowPayload> {
        let sid = parse_id(&id)?;
        let Some(mut wf) = service(ctx).workflow(sid).await.map_err(svc)? else {
            return Ok(RenameWorkflowPayload { workflow: None });
        };
        wf.data.name = name;
        let s = service(ctx).save_workflow(Some(sid), wf.data).await.map_err(svc)?;
        Ok(RenameWorkflowPayload { workflow: Some(Workflow::from_stored(&s)) })
    }
    async fn delete_workflow(&self, ctx: &Context<'_>, id: ID) -> Result<DeleteWorkflowPayload> {
        let removed = service(ctx).delete_workflow(parse_id(&id)?).await.map_err(svc)?;
        Ok(DeleteWorkflowPayload { deleted_id: removed.then_some(id) })
    }

    // ---- plugins ----
    async fn install_plugin_package(&self, ctx: &Context<'_>, input: InstallPluginPackageInput) -> Result<InstallPluginPackagePayload> {
        let src = input.source;
        // Corvid installs from a manifest file (JSON); URL / store sources are not fetched.
        let (json, origin) = if let Some(file) = src.file {
            let mut content = file.value(ctx)?.content;
            let mut bytes = Vec::new();
            std::io::Read::read_to_end(&mut content, &mut bytes).map_err(|e| async_graphql::Error::new(e.to_string()))?;
            (String::from_utf8_lossy(&bytes).into_owned(), "FILE")
        } else {
            return Ok(InstallPluginPackagePayload {
                package: None,
                error: Some(crate::errors::other("UNSUPPORTED_SOURCE: corvid installs from a manifest file")),
            });
        };
        match service(ctx).install_plugin_package(&json, origin).await {
            Ok(pkg) => {
                let plugins = service(ctx).package_plugins(pkg.id).await.map_err(svc)?;
                Ok(InstallPluginPackagePayload { package: Some(PluginPackage::build(&pkg, plugins)), error: None })
            }
            Err(SvcError::Invalid(m)) => Ok(InstallPluginPackagePayload { package: None, error: Some(crate::errors::other(&m)) }),
            Err(SvcError::Store(corvid_store::Error::Conflict(m))) => {
                Ok(InstallPluginPackagePayload { package: None, error: Some(crate::errors::other(&m)) })
            }
            Err(e) => Err(svc(e)),
        }
    }
    async fn toggle_plugin(&self, ctx: &Context<'_>, id: ID, enabled: bool) -> Result<TogglePluginPayload> {
        match service(ctx).set_plugin_enabled(parse_id(&id)?, enabled).await.map_err(svc)? {
            Some(row) => {
                let pkg = service(ctx).plugin_package(row.package_id).await.map_err(svc)?;
                let plugin = Plugin::from_row(row);
                Ok(TogglePluginPayload { plugin: Some(plugin), package: pkg_or_none(ctx, pkg).await?, error: None })
            }
            None => Ok(TogglePluginPayload { plugin: None, package: None, error: Some(crate::errors::unknown_id(id.to_string())) }),
        }
    }
    async fn uninstall_plugin_package(&self, ctx: &Context<'_>, id: ID) -> Result<UninstallPluginPackagePayload> {
        let removed = service(ctx).delete_plugin_package(parse_id(&id)?).await.map_err(svc)?;
        Ok(UninstallPluginPackagePayload { deleted_id: removed.then_some(id) })
    }

    // ---- upstream proxies ----
    async fn create_upstream_proxy_http(&self, ctx: &Context<'_>, input: CreateUpstreamProxyHttpInput) -> Result<CreateUpstreamProxyHttpPayload> {
        let row = service(ctx).create_upstream_proxy(http_new(input)).await.map_err(svc)?;
        Ok(CreateUpstreamProxyHttpPayload { proxy: Some(UpstreamProxyHttp::from_row(&row)) })
    }
    async fn create_upstream_proxy_socks(&self, ctx: &Context<'_>, input: CreateUpstreamProxySocksInput) -> Result<CreateUpstreamProxySocksPayload> {
        let row = service(ctx).create_upstream_proxy(socks_new(input)).await.map_err(svc)?;
        Ok(CreateUpstreamProxySocksPayload { proxy: Some(UpstreamProxySocks::from_row(&row)) })
    }
    async fn toggle_upstream_proxy_http(&self, ctx: &Context<'_>, id: ID, enabled: bool) -> Result<ToggleUpstreamProxyHttpPayload> {
        let row = service(ctx).set_upstream_proxy_enabled(parse_id(&id)?, enabled).await.map_err(svc)?;
        Ok(ToggleUpstreamProxyHttpPayload { proxy: row.as_ref().map(UpstreamProxyHttp::from_row) })
    }
    async fn toggle_upstream_proxy_socks(&self, ctx: &Context<'_>, id: ID, enabled: bool) -> Result<ToggleUpstreamProxySocksPayload> {
        let row = service(ctx).set_upstream_proxy_enabled(parse_id(&id)?, enabled).await.map_err(svc)?;
        Ok(ToggleUpstreamProxySocksPayload { proxy: row.as_ref().map(UpstreamProxySocks::from_row) })
    }
    async fn delete_upstream_proxy_http(&self, ctx: &Context<'_>, id: ID) -> Result<DeleteUpstreamProxyHttpPayload> {
        let removed = service(ctx).delete_upstream_proxy(parse_id(&id)?).await.map_err(svc)?;
        Ok(DeleteUpstreamProxyHttpPayload { deleted_id: removed.then_some(id) })
    }
    async fn delete_upstream_proxy_socks(&self, ctx: &Context<'_>, id: ID) -> Result<DeleteUpstreamProxySocksPayload> {
        let removed = service(ctx).delete_upstream_proxy(parse_id(&id)?).await.map_err(svc)?;
        Ok(DeleteUpstreamProxySocksPayload { deleted_id: removed.then_some(id) })
    }

    // ---- invisible (transparent) proxy ----
    async fn set_invisible_proxy(&self, ctx: &Context<'_>, input: SetInvisibleProxyInput) -> Result<SetInvisibleProxyPayload> {
        let svc_ref = service(ctx);
        let cfg = svc_ref.set_invisible_proxy_config(input.into()).await.map_err(svc)?;
        Ok(SetInvisibleProxyPayload { invisible_proxy: Some(InvisibleProxy::build(&cfg, svc_ref.invisible_proxy_running())) })
    }

    // ---- OOB interaction client ----
    async fn set_oob_config(&self, ctx: &Context<'_>, input: SetOobConfigInput) -> Result<SetOobConfigPayload> {
        let svc_ref = service(ctx);
        let cfg = svc_ref.set_oob_config(input.into()).await.map_err(svc)?;
        Ok(SetOobConfigPayload { config: Some(OobClientConfig::build(&cfg, svc_ref.oob_running())) })
    }
    async fn generate_oob_payload(&self, ctx: &Context<'_>) -> Result<GenerateOobPayloadPayload> {
        let payload = service(ctx).new_oob_payload().await.map_err(svc)?;
        Ok(GenerateOobPayloadPayload { payload: Some(payload.into()) })
    }
    async fn clear_oob_interactions(&self, ctx: &Context<'_>, correlation: Option<String>) -> Result<ClearOobInteractionsPayload> {
        let n = service(ctx).clear_oob_interactions(correlation.as_deref()).await.map_err(svc)?;
        Ok(ClearOobInteractionsPayload { removed: n as i32 })
    }

    // ---- AI assistant ----
    async fn set_ai_config(&self, ctx: &Context<'_>, input: SetAiConfigInput) -> Result<SetAiConfigPayload> {
        let svc_ref = service(ctx);
        let current = svc_ref.ai_config().await.map_err(svc)?;
        let cfg = svc_ref.set_ai_config(input.merge(&current)?).await.map_err(svc)?;
        Ok(SetAiConfigPayload { config: Some(AiClientConfig::build(&cfg)) })
    }
    async fn ai_chat(&self, ctx: &Context<'_>, messages: Vec<AiMessageInput>) -> Result<AiReplyPayload> {
        let msgs = messages.into_iter().map(Into::into).collect();
        let reply = service(ctx).ai_chat(msgs).await.map_err(svc)?;
        Ok(AiReplyPayload { reply })
    }
    async fn ai_analyze_request(&self, ctx: &Context<'_>, id: ID) -> Result<AiReplyPayload> {
        let reply = service(ctx).ai_analyze_request(parse_id(&id)?).await.map_err(svc)?;
        Ok(AiReplyPayload { reply })
    }
    async fn ai_suggest_payloads(&self, ctx: &Context<'_>, id: ID) -> Result<AiReplyPayload> {
        let reply = service(ctx).ai_suggest_payloads(parse_id(&id)?).await.map_err(svc)?;
        Ok(AiReplyPayload { reply })
    }
    async fn ai_ask(&self, ctx: &Context<'_>, question: String, request_id: Option<ID>) -> Result<AiReplyPayload> {
        let rid = request_id.map(|i| parse_id(&i)).transpose()?;
        let reply = service(ctx).ai_ask(question, rid).await.map_err(svc)?;
        Ok(AiReplyPayload { reply })
    }
    async fn reset_ai_usage(&self, ctx: &Context<'_>) -> Result<ResetAiUsagePayload> {
        service(ctx).reset_ai_usage().await.map_err(svc)?;
        Ok(ResetAiUsagePayload { success: true })
    }
    /// `kind`: `chat` (default) or `agent`.
    async fn create_ai_conversation(&self, ctx: &Context<'_>, title: Option<String>, kind: Option<String>) -> Result<AiConversationPayload> {
        let c = service(ctx).create_ai_conversation(title.as_deref().unwrap_or(""), kind.as_deref().unwrap_or("chat")).await.map_err(svc)?;
        Ok(AiConversationPayload { conversation: Some(AiConversation::build(&c, &[])) })
    }
    /// `role`: system, user, assistant or tool. `toolCalls`: JSON text.
    async fn append_ai_message(
        &self,
        ctx: &Context<'_>,
        #[graphql(name = "conversationId")] conversation_id: ID,
        role: String,
        content: String,
        #[graphql(name = "toolCalls")] tool_calls: Option<String>,
    ) -> Result<AppendAiMessagePayload> {
        let m = service(ctx).append_ai_message(parse_id(&conversation_id)?, &role, &content, tool_calls.as_deref()).await.map_err(svc)?;
        Ok(AppendAiMessagePayload { message: Some(AiConversationMessage::build(&m)) })
    }
    async fn rename_ai_conversation(&self, ctx: &Context<'_>, id: ID, title: String) -> Result<AiConversationPayload> {
        let c = service(ctx).rename_ai_conversation(parse_id(&id)?, &title).await.map_err(svc)?;
        Ok(AiConversationPayload { conversation: Some(AiConversation::build(&c, &[])) })
    }
    async fn delete_ai_conversation(&self, ctx: &Context<'_>, id: ID) -> Result<DeleteAiConversationPayload> {
        let ok = service(ctx).delete_ai_conversation(parse_id(&id)?).await.map_err(svc)?;
        Ok(DeleteAiConversationPayload { deleted_id: ok.then_some(id) })
    }
    /// Natural-language question → HTTPQL (validated by the parser, one retry).
    async fn ai_suggest_httpql(&self, ctx: &Context<'_>, question: String) -> Result<AiSuggestHttpqlPayload> {
        let query = service(ctx).ai_suggest_httpql(&question).await.map_err(svc)?;
        Ok(AiSuggestHttpqlPayload { query })
    }
    /// Description → a validated match & replace rule (JSON). Not saved.
    async fn ai_suggest_tamper_rule(&self, ctx: &Context<'_>, description: String) -> Result<AiSuggestTamperRulePayload> {
        let rule = service(ctx).ai_suggest_tamper_rule(&description).await.map_err(svc)?;
        Ok(AiSuggestTamperRulePayload { rule: rule.to_string() })
    }
    /// Severity and false-positive estimates; findings are not modified.
    async fn ai_triage_findings(&self, ctx: &Context<'_>, ids: Vec<ID>) -> Result<AiTriageFindingsPayload> {
        let ids = ids.iter().map(parse_id).collect::<Result<Vec<_>>>()?;
        let t = service(ctx).ai_triage_findings(&ids).await.map_err(svc)?;
        Ok(AiTriageFindingsPayload {
            triage: t
                .into_iter()
                .map(|x| AiFindingTriage { finding_id: gid(x.finding_id), severity: x.severity, false_positive_likelihood: x.false_positive_likelihood, rationale: x.rationale })
                .collect(),
        })
    }
    /// Markdown report over the findings (all visible ones when `findingIds` is null); the
    /// plain report when the assistant is disabled.
    async fn ai_report(&self, ctx: &Context<'_>, #[graphql(name = "findingIds")] finding_ids: Option<Vec<ID>>) -> Result<AiReportPayload> {
        let ids = finding_ids.map(|v| v.iter().map(parse_id).collect::<Result<Vec<_>>>()).transpose()?;
        let markdown = service(ctx).ai_report(ids.as_deref()).await.map_err(svc)?;
        Ok(AiReportPayload { markdown })
    }

    // ---- WebSocket replay (Corvid extension) ----
    async fn replay_stream_ws_message(
        &self,
        ctx: &Context<'_>,
        stream_id: ID,
        input: ReplayStreamWsMessageInput,
    ) -> Result<ReplayStreamWsMessagePayload> {
        let sid = parse_id(&stream_id)?;
        let text = match input.format.unwrap_or(StreamWsMessageFormat::Text) {
            StreamWsMessageFormat::Text => true,
            StreamWsMessageFormat::Binary => false,
            _ => return Err(async_graphql::Error::new("only TEXT and BINARY messages can be replayed")),
        };
        let to_server = input.direction == StreamMessageDirection::Client;
        service(ctx).replay_ws_message(sid, to_server, text, input.raw.0).await.map_err(svc)?;
        Ok(ReplayStreamWsMessagePayload { stream_id })
    }

    // ---- DNS overrides ----
    async fn set_dns_overrides(&self, ctx: &Context<'_>, input: SetDnsOverridesInput) -> Result<SetDnsOverridesPayload> {
        let cfg = service(ctx).set_dns_overrides(input.into()).await.map_err(svc)?;
        Ok(SetDnsOverridesPayload { dns_overrides: Some(DnsOverrides::build(&cfg)) })
    }
}


/// Held intercept messages of one kind, with their numeric ids.
async fn held_messages(ctx: &Context<'_>, kind: InterceptKind) -> Result<Vec<(i64, InterceptMessage)>> {
    let svc_ref = service(ctx);
    let mut out = Vec::new();
    for p in svc_ref.intercept.list() {
        let node = match (kind, p.kind) {
            (InterceptKind::Request, corvid_service::intercept::Kind::Request) => {
                // Held requests are stored only once forwarded: show the held bytes.
                let created = corvid_httpql::sql::format_date(&p.created_at);
                let request = Request::held(&p.target, p.raw.clone(), &created, project(ctx).await?);
                InterceptMessage::InterceptRequestMessage(InterceptRequestMessage { id: gid(p.id as i64), request })
            }
            (InterceptKind::Response, corvid_service::intercept::Kind::Response) => {
                let project = project(ctx).await?;
                let created = corvid_httpql::sql::format_date(&p.created_at);
                // The request is stored before it goes upstream; fall back to the held copy.
                let stored = match p.request_id {
                    Some(rid) => project.request(rid).await.map_err(crate::state::db)?,
                    None => None,
                };
                let request = match stored {
                    Some(row) => Request { row, project: project.clone(), held_raw: None },
                    None => Request::held(&p.target, p.request_raw.clone().unwrap_or_default(), &created, project.clone()),
                };
                let response = crate::requests::Response::held(p.raw.clone(), &created, project);
                InterceptMessage::InterceptResponseMessage(InterceptResponseMessage { id: gid(p.id as i64), request, response })
            }
            (InterceptKind::StreamWs, corvid_service::intercept::Kind::StreamWs) => {
                let Some(ws) = &p.ws else { continue };
                let id = gid(p.id as i64);
                let head = StreamWsMessageEdit {
                    id: id.clone(),
                    direction: if ws.direction == corvid_proxy::ws::Direction::ClientToServer { StreamMessageDirection::Client } else { StreamMessageDirection::Server },
                    format: if ws.opcode == 0x1 { StreamWsMessageFormat::Text } else { StreamWsMessageFormat::Binary },
                    length: p.raw.len().min(i32::MAX as usize) as i32,
                    raw: Blob(p.raw.clone()),
                    alteration: crate::requests::Alteration::None,
                    created_at: Timestamp::from_stored(&corvid_httpql::sql::format_date(&p.created_at)),
                };
                InterceptMessage::InterceptStreamWsMessage(InterceptStreamWsMessage { id: id.clone(), message: StreamWsMessage { id, head } })
            }
            _ => continue,
        };
        out.push((p.id as i64, node));
    }
    Ok(out)
}

async fn pkg_or_none(ctx: &Context<'_>, pkg: Option<corvid_store::PluginPackageRow>) -> Result<Option<PluginPackage>> {
    match pkg {
        Some(p) => {
            let plugins = service(ctx).package_plugins(p.id).await.map_err(svc)?;
            Ok(Some(PluginPackage::build(&p, plugins)))
        }
        None => Ok(None),
    }
}

#[derive(InputObject)]
pub struct InstallPluginPackageInput {
    pub source: PluginPackageSource,
}

#[derive(InputObject)]
pub struct PluginPackageSource {
    pub file: Option<async_graphql::Upload>,
    pub url: Option<crate::scalars::Url>,
    pub manifest_id: Option<ID>,
}

#[derive(SimpleObject)]
pub struct InstallPluginPackagePayload {
    pub package: Option<PluginPackage>,
    pub error: Option<crate::errors::OtherUserError>,
}

#[derive(SimpleObject)]
pub struct TogglePluginPayload {
    pub plugin: Option<Plugin>,
    pub package: Option<PluginPackage>,
    pub error: Option<crate::errors::UnknownIdUserError>,
}

#[derive(SimpleObject)]
pub struct UninstallPluginPackagePayload {
    pub deleted_id: Option<ID>,
}

#[derive(InputObject)]
pub struct CreateWorkflowInput {
    pub definition: crate::scalars::JsonObject,
    pub global: bool,
}

#[derive(SimpleObject)]
pub struct CreateWorkflowPayload {
    pub workflow: Option<Workflow>,
    pub error: Option<crate::errors::OtherUserError>,
}

#[derive(SimpleObject)]
pub struct RenameWorkflowPayload {
    pub workflow: Option<Workflow>,
}

#[derive(SimpleObject)]
pub struct DeleteWorkflowPayload {
    pub deleted_id: Option<ID>,
}

#[derive(InputObject)]
pub struct UploadHostedFileInput {
    pub name: String,
    pub file: async_graphql::Upload,
}

#[derive(SimpleObject)]
pub struct UploadHostedFilePayload {
    pub hosted_file: Option<HostedFile>,
}

#[derive(SimpleObject)]
pub struct RenameHostedFilePayload {
    pub hosted_file: Option<HostedFile>,
}

#[derive(SimpleObject)]
pub struct DeleteHostedFilePayload {
    pub deleted_id: Option<ID>,
}

// Extra payloads referenced above.

#[derive(SimpleObject)]
pub struct HideFindingsPayload {
    pub findings: Option<Vec<Finding>>,
}

#[derive(SimpleObject)]
pub struct CreateTamperRuleCollectionPayload {
    pub collection: Option<TamperRuleCollection>,
}

#[derive(SimpleObject)]
pub struct DeleteTamperRuleCollectionPayload {
    pub deleted_id: Option<ID>,
}
