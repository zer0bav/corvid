//! Environments: named variable sets, with a global environment that is always present.
//! Variables are referenced as `{{name}}` in Replay and Automate.

use corvid_store::Stored;

use crate::{Environment, Error, Result, Service, ServiceEvent, Variable};

const SELECTED: &str = "environment.selected";

impl Service {
    pub async fn environments(&self) -> Result<Vec<Stored<Environment>>> {
        let p = self.project().await?;
        let mut envs = p.docs::<Environment>().await?;
        if !envs.iter().any(|e| e.global) {
            envs.insert(
                0,
                p.insert_doc(&Environment {
                    name: "Global".into(),
                    version: 1,
                    variables: Vec::new(),
                    global: true,
                })
                .await?,
            );
        }
        Ok(envs)
    }

    pub async fn environment(&self, id: i64) -> Result<Option<Stored<Environment>>> {
        Ok(self.environments().await?.into_iter().find(|e| e.id == id))
    }

    /// (global, selected)
    pub async fn environment_context(
        &self,
    ) -> Result<(Option<Stored<Environment>>, Option<Stored<Environment>>)> {
        let envs = self.environments().await?;
        let selected: Option<i64> = self
            .project()
            .await?
            .kv_get(SELECTED)
            .await?
            .and_then(|s| s.parse().ok());
        let global = envs.iter().find(|e| e.global).cloned();
        let selected = selected.and_then(|id| envs.into_iter().find(|e| e.id == id));
        Ok((global, selected))
    }

    pub async fn create_environment(
        &self,
        name: &str,
        variables: Vec<Variable>,
    ) -> Result<Stored<Environment>> {
        let p = self.project().await?;
        if self.environments().await?.iter().any(|e| e.name == name) {
            return Err(Error::NameTaken(name.into()));
        }
        let e = p
            .insert_doc(&Environment {
                name: name.into(),
                version: 1,
                variables,
                global: false,
            })
            .await?;
        self.emit(ServiceEvent::EnvironmentsChanged);
        Ok(e)
    }

    /// Update with optimistic versioning: `version` must match the stored one.
    pub async fn update_environment(
        &self,
        id: i64,
        name: &str,
        version: i32,
        variables: Vec<Variable>,
    ) -> Result<Stored<Environment>> {
        let p = self.project().await?;
        let envs = self.environments().await?;
        let cur = envs
            .iter()
            .find(|e| e.id == id)
            .ok_or_else(|| Error::UnknownId(id.to_string()))?;
        if envs.iter().any(|e| e.id != id && e.name == name) {
            return Err(Error::NameTaken(name.into()));
        }
        if version < cur.version {
            return Err(Error::Invalid(
                "a newer version of this environment exists".into(),
            ));
        }
        let e = Environment {
            name: name.into(),
            version: cur.version + 1,
            variables,
            global: cur.global,
        };
        let out = p.update_doc(id, &e).await?;
        self.emit(ServiceEvent::EnvironmentsChanged);
        Ok(out)
    }

    pub async fn delete_environment(&self, id: i64) -> Result<()> {
        let p = self.project().await?;
        let e = self
            .environment(id)
            .await?
            .ok_or_else(|| Error::UnknownId(id.to_string()))?;
        if e.global {
            return Err(Error::Invalid(
                "the global environment cannot be deleted".into(),
            ));
        }
        p.delete_doc::<Environment>(id).await?;
        if p.kv_get(SELECTED).await?.as_deref() == Some(id.to_string().as_str()) {
            p.kv_set(SELECTED, None).await?;
        }
        self.emit(ServiceEvent::EnvironmentsChanged);
        Ok(())
    }

    pub async fn select_environment(&self, id: Option<i64>) -> Result<Option<Stored<Environment>>> {
        let p = self.project().await?;
        let env = match id {
            Some(id) => Some(
                self.environment(id)
                    .await?
                    .ok_or_else(|| Error::UnknownId(id.to_string()))?,
            ),
            None => None,
        };
        p.kv_set(SELECTED, id.map(|i| i.to_string()).as_deref())
            .await?;
        self.emit(ServiceEvent::EnvironmentsChanged);
        Ok(env)
    }

    /// Resolved variables: selected environment first, then global.
    pub async fn variables(&self) -> Result<Vec<(String, String)>> {
        let (global, selected) = self.environment_context().await?;
        let mut out: Vec<(String, String)> = Vec::new();
        for e in [selected, global].into_iter().flatten() {
            for v in &e.variables {
                if !out.iter().any(|(n, _)| n == &v.name) {
                    out.push((v.name.clone(), v.value.clone()));
                }
            }
        }
        Ok(out)
    }

    /// Replace `{{name}}` references with environment values (unknown names are kept).
    pub async fn substitute(&self, raw: &[u8]) -> Result<Vec<u8>> {
        if !raw.windows(2).any(|w| w == b"{{") {
            return Ok(raw.to_vec());
        }
        Ok(substitute(raw, &self.variables().await?))
    }
}

pub fn substitute(raw: &[u8], vars: &[(String, String)]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        if raw[i..].starts_with(b"{{") {
            if let Some(end) = raw[i + 2..].windows(2).position(|w| w == b"}}") {
                let name = String::from_utf8_lossy(&raw[i + 2..i + 2 + end])
                    .trim()
                    .to_string();
                if let Some((_, v)) = vars.iter().find(|(n, _)| *n == name) {
                    out.extend_from_slice(v.as_bytes());
                    i += end + 4;
                    continue;
                }
            }
        }
        out.push(raw[i]);
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn subst() {
        let v = vec![("token".to_string(), "abc".to_string())];
        assert_eq!(
            super::substitute(b"A {{token}} {{ token }} {{nope}} {{", &v),
            b"A abc abc {{nope}} {{"
        );
    }
}
