// Match & Replace (tamper) GraphQL types. Included into services.rs.
// The upstream schema splits a rule into a section → operation → matcher/replacer
// tree; Corvid stores one `Section` + `Operation`, mapped here.

use corvid_service::model::{Matcher, Operation, Replacer, Section};

#[derive(SimpleObject)]
pub struct TamperMatcherValue {
    pub value: String,
}
#[derive(SimpleObject)]
pub struct TamperMatcherRegex {
    pub regex: String,
}
#[derive(SimpleObject)]
pub struct TamperMatcherFull {
    pub full: bool,
}
#[derive(SimpleObject)]
pub struct TamperMatcherName {
    pub name: String,
}

#[derive(Union)]
pub enum TamperMatcherRaw {
    Value(TamperMatcherValue),
    Regex(TamperMatcherRegex),
    Full(TamperMatcherFull),
}

fn matcher_raw(m: &Matcher) -> TamperMatcherRaw {
    match m {
        Matcher::Value(v) => TamperMatcherRaw::Value(TamperMatcherValue { value: v.clone() }),
        Matcher::Regex(r) => TamperMatcherRaw::Regex(TamperMatcherRegex { regex: r.clone() }),
        Matcher::Full => TamperMatcherRaw::Full(TamperMatcherFull { full: true }),
    }
}

#[derive(SimpleObject)]
pub struct TamperReplacerTerm {
    pub term: String,
}
#[derive(SimpleObject)]
pub struct TamperReplacerWorkflow {
    pub id: ID,
}

#[derive(Union)]
pub enum TamperReplacer {
    Term(TamperReplacerTerm),
    Workflow(TamperReplacerWorkflow),
}

fn replacer(r: &Replacer) -> TamperReplacer {
    match r {
        Replacer::Term(t) => TamperReplacer::Term(TamperReplacerTerm { term: t.clone() }),
        Replacer::Workflow(id) => TamperReplacer::Workflow(TamperReplacerWorkflow { id: ID(id.clone()) }),
    }
}

macro_rules! raw_op {
    ($name:ident) => {
        #[derive(SimpleObject)]
        pub struct $name {
            pub matcher: TamperMatcherRaw,
            pub replacer: TamperReplacer,
        }
    };
}
raw_op!(TamperOperationHeaderRaw);
raw_op!(TamperOperationBodyRaw);
raw_op!(TamperOperationAllRaw);
raw_op!(TamperOperationFirstLineRaw);
raw_op!(TamperOperationPathRaw);
raw_op!(TamperOperationQueryRaw);

#[derive(SimpleObject)]
pub struct TamperOperationHeaderAdd {
    pub matcher: TamperMatcherName,
    pub replacer: TamperReplacer,
}
#[derive(SimpleObject)]
pub struct TamperOperationHeaderUpdate {
    pub matcher: TamperMatcherName,
    pub replacer: TamperReplacer,
}
#[derive(SimpleObject)]
pub struct TamperOperationHeaderRemove {
    pub matcher: TamperMatcherName,
}
#[derive(SimpleObject)]
pub struct TamperOperationMethodUpdate {
    pub replacer: TamperReplacer,
}
#[derive(SimpleObject)]
pub struct TamperOperationStatusCodeUpdate {
    pub replacer: TamperReplacer,
}
#[derive(SimpleObject)]
pub struct TamperOperationSniRaw {
    pub replacer: TamperReplacer,
}

#[derive(Union)]
pub enum TamperOperationHeader {
    Raw(TamperOperationHeaderRaw),
    Update(TamperOperationHeaderUpdate),
    Add(TamperOperationHeaderAdd),
    Remove(TamperOperationHeaderRemove),
}

#[derive(Union)]
pub enum TamperOperationBody {
    Raw(TamperOperationBodyRaw),
}
#[derive(Union)]
pub enum TamperOperationAll {
    Raw(TamperOperationAllRaw),
}
#[derive(Union)]
pub enum TamperOperationFirstLine {
    Raw(TamperOperationFirstLineRaw),
}
#[derive(Union)]
pub enum TamperOperationPath {
    Raw(TamperOperationPathRaw),
}
#[derive(Union)]
pub enum TamperOperationQuery {
    Raw(TamperOperationQueryRaw),
    Update(TamperOperationHeaderUpdate),
    Add(TamperOperationHeaderAdd),
    Remove(TamperOperationHeaderRemove),
}
#[derive(Union)]
pub enum TamperOperationMethod {
    Update(TamperOperationMethodUpdate),
}
#[derive(Union)]
pub enum TamperOperationStatusCode {
    Update(TamperOperationStatusCodeUpdate),
}
#[derive(Union)]
pub enum TamperOperationSni {
    Raw(TamperOperationSniRaw),
}

fn header_op(op: &Operation) -> TamperOperationHeader {
    match op {
        Operation::Raw { matcher, replacer: rp } => TamperOperationHeader::Raw(TamperOperationHeaderRaw { matcher: matcher_raw(matcher), replacer: replacer(rp) }),
        Operation::Update { name, replacer: r } => TamperOperationHeader::Update(TamperOperationHeaderUpdate { matcher: TamperMatcherName { name: name.clone() }, replacer: replacer(r) }),
        Operation::Add { name, replacer: r } => TamperOperationHeader::Add(TamperOperationHeaderAdd { matcher: TamperMatcherName { name: name.clone() }, replacer: replacer(r) }),
        Operation::Remove { name } => TamperOperationHeader::Remove(TamperOperationHeaderRemove { matcher: TamperMatcherName { name: name.clone() } }),
    }
}

fn query_op(op: &Operation) -> TamperOperationQuery {
    match op {
        Operation::Raw { matcher, replacer: rp } => TamperOperationQuery::Raw(TamperOperationQueryRaw { matcher: matcher_raw(matcher), replacer: replacer(rp) }),
        Operation::Update { name, replacer: r } => TamperOperationQuery::Update(TamperOperationHeaderUpdate { matcher: TamperMatcherName { name: name.clone() }, replacer: replacer(r) }),
        Operation::Add { name, replacer: r } => TamperOperationQuery::Add(TamperOperationHeaderAdd { matcher: TamperMatcherName { name: name.clone() }, replacer: replacer(r) }),
        Operation::Remove { name } => TamperOperationQuery::Remove(TamperOperationHeaderRemove { matcher: TamperMatcherName { name: name.clone() } }),
    }
}

fn raw_of(op: &Operation) -> (TamperMatcherRaw, TamperReplacer) {
    match op {
        Operation::Raw { matcher, replacer: rp } => (matcher_raw(matcher), replacer(rp)),
        Operation::Update { replacer: r, .. } | Operation::Add { replacer: r, .. } => (TamperMatcherRaw::Full(TamperMatcherFull { full: true }), replacer(r)),
        Operation::Remove { .. } => (TamperMatcherRaw::Full(TamperMatcherFull { full: true }), TamperReplacer::Term(TamperReplacerTerm { term: String::new() })),
    }
}

macro_rules! section {
    ($name:ident, $op:ty) => {
        #[derive(SimpleObject)]
        pub struct $name {
            pub operation: $op,
        }
    };
    ($name:ident, $op:ty, $gqlname:literal) => {
        #[derive(SimpleObject)]
        #[graphql(name = $gqlname)]
        pub struct $name {
            pub operation: $op,
        }
    };
}
section!(TamperSectionRequestHeader, TamperOperationHeader);
section!(TamperSectionResponseHeader, TamperOperationHeader);
section!(TamperSectionRequestBody, TamperOperationBody);
section!(TamperSectionResponseBody, TamperOperationBody);
section!(TamperSectionRequestAll, TamperOperationAll);
section!(TamperSectionResponseAll, TamperOperationAll);
section!(TamperSectionRequestFirstLine, TamperOperationFirstLine);
section!(TamperSectionResponseFirstLine, TamperOperationFirstLine);
section!(TamperSectionRequestPath, TamperOperationPath);
section!(TamperSectionRequestQuery, TamperOperationQuery);
section!(TamperSectionRequestMethod, TamperOperationMethod);
section!(TamperSectionResponseStatusCode, TamperOperationStatusCode);
section!(TamperSectionRequestSni, TamperOperationSni, "TamperSectionRequestSNI");


#[derive(Union)]
pub enum TamperSection {
    RequestMethod(TamperSectionRequestMethod),
    RequestPath(TamperSectionRequestPath),
    RequestQuery(TamperSectionRequestQuery),
    RequestBody(TamperSectionRequestBody),
    RequestFirstLine(TamperSectionRequestFirstLine),
    RequestHeader(TamperSectionRequestHeader),
    RequestAll(TamperSectionRequestAll),
    RequestSni(TamperSectionRequestSni),
    ResponseBody(TamperSectionResponseBody),
    ResponseStatusCode(TamperSectionResponseStatusCode),
    ResponseFirstLine(TamperSectionResponseFirstLine),
    ResponseHeader(TamperSectionResponseHeader),
    ResponseAll(TamperSectionResponseAll),
}

fn to_section(section: Section, op: &Operation) -> TamperSection {
    let (m, r) = raw_of(op);
    match section {
        Section::RequestHeader => TamperSection::RequestHeader(TamperSectionRequestHeader { operation: header_op(op) }),
        Section::ResponseHeader => TamperSection::ResponseHeader(TamperSectionResponseHeader { operation: header_op(op) }),
        Section::RequestQuery => TamperSection::RequestQuery(TamperSectionRequestQuery { operation: query_op(op) }),
        Section::RequestBody => TamperSection::RequestBody(TamperSectionRequestBody { operation: TamperOperationBody::Raw(TamperOperationBodyRaw { matcher: m, replacer: r }) }),
        Section::ResponseBody => TamperSection::ResponseBody(TamperSectionResponseBody { operation: TamperOperationBody::Raw(TamperOperationBodyRaw { matcher: m, replacer: r }) }),
        Section::RequestAll => TamperSection::RequestAll(TamperSectionRequestAll { operation: TamperOperationAll::Raw(TamperOperationAllRaw { matcher: m, replacer: r }) }),
        Section::ResponseAll | Section::WsUpstream | Section::WsDownstream => {
            TamperSection::ResponseAll(TamperSectionResponseAll { operation: TamperOperationAll::Raw(TamperOperationAllRaw { matcher: m, replacer: r }) })
        }
        Section::RequestFirstLine => TamperSection::RequestFirstLine(TamperSectionRequestFirstLine { operation: TamperOperationFirstLine::Raw(TamperOperationFirstLineRaw { matcher: m, replacer: r }) }),
        Section::ResponseFirstLine => TamperSection::ResponseFirstLine(TamperSectionResponseFirstLine { operation: TamperOperationFirstLine::Raw(TamperOperationFirstLineRaw { matcher: m, replacer: r }) }),
        Section::RequestPath => TamperSection::RequestPath(TamperSectionRequestPath { operation: TamperOperationPath::Raw(TamperOperationPathRaw { matcher: m, replacer: r }) }),
        Section::RequestMethod => TamperSection::RequestMethod(TamperSectionRequestMethod { operation: TamperOperationMethod::Update(TamperOperationMethodUpdate { replacer: r }) }),
        Section::ResponseStatusCode => TamperSection::ResponseStatusCode(TamperSectionResponseStatusCode { operation: TamperOperationStatusCode::Update(TamperOperationStatusCodeUpdate { replacer: r }) }),
        Section::RequestSni => TamperSection::RequestSni(TamperSectionRequestSni { operation: TamperOperationSni::Raw(TamperOperationSniRaw { replacer: r }) }),
    }
}

#[derive(SimpleObject)]
pub struct TamperRuleEnable {
    pub rank: i32,
}

pub struct TamperRule(Stored<model::TamperRule>);

#[Object]
impl TamperRule {
    async fn id(&self) -> ID {
        gid(self.0.id)
    }
    async fn name(&self) -> &str {
        &self.0.name
    }
    async fn section(&self) -> TamperSection {
        to_section(self.0.section, &self.0.operation)
    }
    async fn condition(&self) -> Option<QueryClause> {
        self.0.condition.clone().filter(|c| !c.trim().is_empty()).map(|c| QueryClause::Httpql(Httpql { code: c }))
    }
    async fn sources(&self) -> Vec<crate::requests::Source> {
        self.0.sources.iter().map(|s| crate::requests::Source::from_stored(s)).collect()
    }
    async fn enable(&self) -> Option<TamperRuleEnable> {
        self.0.enabled.then_some(TamperRuleEnable { rank: self.0.rank.clamp(0, i32::MAX as i64) as i32 })
    }
}

pub struct TamperRuleCollection {
    collection: Stored<model::TamperCollection>,
    rules: Vec<Stored<model::TamperRule>>,
}

#[Object]
impl TamperRuleCollection {
    async fn id(&self) -> ID {
        gid(self.collection.id)
    }
    async fn name(&self) -> &str {
        &self.collection.name
    }
    async fn rules(&self) -> Vec<TamperRule> {
        self.rules.iter().cloned().map(TamperRule).collect()
    }
}

// ---- inputs ----

#[derive(InputObject)]
pub struct TamperMatcherRawInput {
    pub value: Option<TamperMatcherValueInput>,
    pub regex: Option<TamperMatcherRegexInput>,
    pub full: Option<TamperMatcherFullInput>,
}
#[derive(InputObject)]
pub struct TamperMatcherValueInput {
    pub value: String,
}
#[derive(InputObject)]
pub struct TamperMatcherRegexInput {
    pub regex: String,
}
#[derive(InputObject)]
pub struct TamperMatcherFullInput {
    pub full: bool,
}
#[derive(InputObject)]
pub struct TamperMatcherNameInput {
    pub name: String,
}

impl TamperMatcherRawInput {
    fn to_model(self) -> Matcher {
        if let Some(v) = self.value {
            Matcher::Value(v.value)
        } else if let Some(r) = self.regex {
            Matcher::Regex(r.regex)
        } else {
            Matcher::Full
        }
    }
}

#[derive(InputObject)]
pub struct TamperReplacerInput {
    pub term: Option<TamperReplacerTermInput>,
    pub workflow: Option<TamperReplacerWorkflowInput>,
}
#[derive(InputObject)]
pub struct TamperReplacerTermInput {
    pub term: String,
}
#[derive(InputObject)]
pub struct TamperReplacerWorkflowInput {
    pub id: ID,
}

impl TamperReplacerInput {
    fn to_model(self) -> Replacer {
        if let Some(t) = self.term {
            Replacer::Term(t.term)
        } else if let Some(w) = self.workflow {
            Replacer::Workflow(w.id.0)
        } else {
            Replacer::Term(String::new())
        }
    }
}

#[derive(InputObject)]
pub struct TamperOperationRawInput {
    pub matcher: TamperMatcherRawInput,
    pub replacer: TamperReplacerInput,
}
#[derive(InputObject)]
pub struct TamperOperationNameReplacerInput {
    pub matcher: TamperMatcherNameInput,
    pub replacer: TamperReplacerInput,
}
#[derive(InputObject)]
pub struct TamperOperationNameInput {
    pub matcher: TamperMatcherNameInput,
}
#[derive(InputObject)]
pub struct TamperOperationReplacerInput {
    pub replacer: TamperReplacerInput,
}

#[derive(InputObject)]
pub struct TamperOperationHeaderInput {
    pub raw: Option<TamperOperationRawInput>,
    pub update: Option<TamperOperationNameReplacerInput>,
    pub add: Option<TamperOperationNameReplacerInput>,
    pub remove: Option<TamperOperationNameInput>,
}
impl TamperOperationHeaderInput {
    fn to_model(self) -> Operation {
        if let Some(r) = self.raw {
            Operation::Raw { matcher: r.matcher.to_model(), replacer: r.replacer.to_model() }
        } else if let Some(u) = self.update {
            Operation::Update { name: u.matcher.name, replacer: u.replacer.to_model() }
        } else if let Some(a) = self.add {
            Operation::Add { name: a.matcher.name, replacer: a.replacer.to_model() }
        } else if let Some(r) = self.remove {
            Operation::Remove { name: r.matcher.name }
        } else {
            Operation::Raw { matcher: Matcher::Full, replacer: Replacer::Term(String::new()) }
        }
    }
}

#[derive(InputObject)]
pub struct TamperOperationRawWrapInput {
    pub raw: TamperOperationRawInput,
}
#[derive(InputObject)]
pub struct TamperOperationUpdateWrapInput {
    pub update: TamperOperationReplacerInput,
}

macro_rules! section_input {
    ($name:ident) => {
        #[derive(InputObject)]
        pub struct $name {
            pub operation: TamperOperationRawWrapInput,
        }
    };
}
section_input!(TamperSectionRequestBodyInput);
section_input!(TamperSectionResponseBodyInput);
section_input!(TamperSectionRequestAllInput);
section_input!(TamperSectionResponseAllInput);
section_input!(TamperSectionRequestFirstLineInput);
section_input!(TamperSectionResponseFirstLineInput);
section_input!(TamperSectionRequestPathInput);

#[derive(InputObject)]
pub struct TamperSectionHeaderInput {
    pub operation: TamperOperationHeaderInput,
}
#[derive(InputObject)]
pub struct TamperSectionQueryInput {
    pub operation: TamperOperationHeaderInput,
}
#[derive(InputObject)]
pub struct TamperSectionMethodInput {
    pub operation: TamperOperationUpdateWrapInput,
}
#[derive(InputObject)]
pub struct TamperSectionStatusCodeInput {
    pub operation: TamperOperationUpdateWrapInput,
}
#[derive(InputObject)]
pub struct TamperSectionSniInput {
    pub operation: TamperOperationUpdateWrapInput,
}

#[derive(InputObject)]
pub struct TamperSectionInput {
    pub request_method: Option<TamperSectionMethodInput>,
    pub request_path: Option<TamperSectionRequestPathInput>,
    pub request_query: Option<TamperSectionQueryInput>,
    pub request_body: Option<TamperSectionRequestBodyInput>,
    pub request_first_line: Option<TamperSectionRequestFirstLineInput>,
    pub request_header: Option<TamperSectionHeaderInput>,
    pub request_all: Option<TamperSectionRequestAllInput>,
    #[graphql(name = "requestSNI")]
    pub request_sni: Option<TamperSectionSniInput>,
    pub response_body: Option<TamperSectionResponseBodyInput>,
    pub response_status_code: Option<TamperSectionStatusCodeInput>,
    pub response_first_line: Option<TamperSectionResponseFirstLineInput>,
    pub response_header: Option<TamperSectionHeaderInput>,
    pub response_all: Option<TamperSectionResponseAllInput>,
}

impl TamperSectionInput {
    fn to_model(self) -> Result<(Section, Operation)> {
        let raw = |o: TamperOperationRawWrapInput| Operation::Raw { matcher: o.raw.matcher.to_model(), replacer: o.raw.replacer.to_model() };
        let upd = |o: TamperOperationUpdateWrapInput| Operation::Update { name: String::new(), replacer: o.update.replacer.to_model() };
        if let Some(s) = self.request_method {
            Ok((Section::RequestMethod, upd(s.operation)))
        } else if let Some(s) = self.request_path {
            Ok((Section::RequestPath, raw(s.operation)))
        } else if let Some(s) = self.request_query {
            Ok((Section::RequestQuery, s.operation.to_model()))
        } else if let Some(s) = self.request_body {
            Ok((Section::RequestBody, raw(s.operation)))
        } else if let Some(s) = self.request_first_line {
            Ok((Section::RequestFirstLine, raw(s.operation)))
        } else if let Some(s) = self.request_header {
            Ok((Section::RequestHeader, s.operation.to_model()))
        } else if let Some(s) = self.request_all {
            Ok((Section::RequestAll, raw(s.operation)))
        } else if let Some(s) = self.request_sni {
            Ok((Section::RequestSni, upd(s.operation)))
        } else if let Some(s) = self.response_body {
            Ok((Section::ResponseBody, raw(s.operation)))
        } else if let Some(s) = self.response_status_code {
            Ok((Section::ResponseStatusCode, upd(s.operation)))
        } else if let Some(s) = self.response_first_line {
            Ok((Section::ResponseFirstLine, raw(s.operation)))
        } else if let Some(s) = self.response_header {
            Ok((Section::ResponseHeader, s.operation.to_model()))
        } else if let Some(s) = self.response_all {
            Ok((Section::ResponseAll, raw(s.operation)))
        } else {
            Err(async_graphql::Error::new("a tamper section is required"))
        }
    }
}

#[derive(InputObject)]
pub struct CreateTamperRuleInput {
    pub collection_id: ID,
    pub name: String,
    pub section: TamperSectionInput,
    pub condition: Option<QueryInput>,
    pub sources: Vec<crate::requests::Source>,
}

#[derive(InputObject)]
pub struct UpdateTamperRuleInput {
    pub name: String,
    pub section: TamperSectionInput,
    pub condition: Option<QueryInput>,
    pub sources: Vec<crate::requests::Source>,
}

#[derive(InputObject)]
pub struct TestTamperRuleInput {
    pub raw: Blob,
    pub section: TamperSectionInput,
}

#[derive(SimpleObject)]
pub struct InvalidRegexUserError {
    pub code: String,
}

#[derive(Union)]
pub enum CreateTamperRuleError {
    InvalidRegexUserError(InvalidRegexUserError),
    OtherUserError(crate::errors::OtherUserError),
}

#[derive(SimpleObject)]
pub struct CreateTamperRulePayload {
    pub rule: Option<TamperRule>,
    pub error: Option<CreateTamperRuleError>,
}

#[derive(SimpleObject)]
pub struct DeleteTamperRulePayload {
    pub deleted_id: Option<ID>,
}

#[derive(SimpleObject)]
pub struct ToggleTamperRulePayload {
    pub rule: Option<TamperRule>,
    pub error: Option<CreateTamperRuleError>,
}

#[derive(SimpleObject)]
pub struct TestTamperRulePayload {
    pub raw: Option<Blob>,
    pub error: Option<CreateTamperRuleError>,
}

fn source_strings(sources: &[crate::requests::Source]) -> Vec<String> {
    sources.iter().map(|s| s.as_core().as_str().to_string()).collect()
}
