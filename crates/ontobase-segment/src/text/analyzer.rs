use std::{borrow::Cow, collections::BTreeMap, sync::Arc};

use tantivy::tokenizer::{LowerCaser, RemoveLongFilter, SimpleTokenizer, TextAnalyzer};

use super::{ExtensionBlock, Invalid, Result, bounded_u32, take, word};

const DEFAULT: &str = "default";

/// The complete identity of a tokenizer and its dictionary. Change the epoch
/// whenever tokenization changes, including filter or dictionary updates.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnalyzerSpec {
    pub profile: String,
    pub epoch: u32,
}

impl AnalyzerSpec {
    /// The implicit analyzer on all text indexes predating TA01.
    pub fn default_spec() -> Self {
        Self {
            profile: DEFAULT.into(),
            epoch: 0,
        }
    }

    pub fn validate(&self) -> Result<()> {
        if !(1..=64).contains(&self.profile.len())
            || !self
                .profile
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"._-".contains(&c))
            || (self.is_default() && self.epoch != 0)
        {
            return Err(Invalid("invalid text analyzer profile or epoch"));
        }
        Ok(())
    }

    pub(crate) fn is_default(&self) -> bool {
        self.profile == DEFAULT
    }

    // Bind both parts in the Tantivy schema too. '@' is outside the profile
    // alphabet and avoids shadowing Tantivy's other built-in tokenizers.
    pub(super) fn tokenizer_name(&self) -> Cow<'_, str> {
        if self.is_default() {
            Cow::Borrowed(DEFAULT)
        } else {
            Cow::Owned(format!("{}@{}", self.profile, self.epoch))
        }
    }

    pub(super) fn encode(&self) -> Result<ExtensionBlock> {
        self.validate()?;
        if self.is_default() {
            return Err(Invalid("default analyzer must be implicit"));
        }
        let mut bytes = Vec::with_capacity(12 + self.profile.len());
        bytes.extend(b"TA01");
        bytes.extend(bounded_u32(self.profile.len())?.to_be_bytes());
        bytes.extend(self.profile.as_bytes());
        bytes.extend(self.epoch.to_be_bytes());
        Ok(ExtensionBlock {
            kind: ExtensionBlock::TEXT_ANALYZER,
            count: 1,
            bytes: bytes.into(),
        })
    }

    pub(crate) fn decode(block: &ExtensionBlock) -> Result<Self> {
        let mut raw = block.bytes.as_ref();
        if block.kind != ExtensionBlock::TEXT_ANALYZER
            || block.count != 1
            || take(&mut raw, 4)? != b"TA01"
        {
            return Err(Invalid("analyzer metadata header"));
        }
        let len = word(&mut raw)? as usize;
        if !(1..=64).contains(&len) {
            return Err(Invalid("analyzer profile length"));
        }
        let profile = std::str::from_utf8(take(&mut raw, len)?)
            .map_err(|_| Invalid("analyzer profile encoding"))?;
        let epoch = word(&mut raw)?;
        if profile == DEFAULT || !raw.is_empty() {
            return Err(Invalid("noncanonical analyzer metadata"));
        }
        let spec = Self {
            profile: profile.into(),
            epoch,
        };
        spec.validate()?;
        Ok(spec)
    }
}

pub(crate) fn analyzer() -> TextAnalyzer {
    TextAnalyzer::builder(SimpleTokenizer::default())
        .filter(RemoveLongFilter::limit(40))
        .filter(LowerCaser)
        .build()
}

type Factory = Arc<dyn Fn() -> TextAnalyzer + Send + Sync>;

/// A host-owned collection of deterministic analyzer factories. Each factory
/// must reproduce the pipeline used to seal documents for this exact epoch.
#[derive(Clone)]
pub struct TextAnalyzerRegistry {
    factories: BTreeMap<(String, u32), Factory>,
}

impl Default for TextAnalyzerRegistry {
    fn default() -> Self {
        let default: Factory = Arc::new(analyzer);
        Self {
            factories: BTreeMap::from([((DEFAULT.into(), 0), default)]),
        }
    }
}

impl TextAnalyzerRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// An existing identity (including the default) cannot be rebound.
    pub fn register(
        &mut self,
        spec: AnalyzerSpec,
        factory: impl Fn() -> TextAnalyzer + Send + Sync + 'static,
    ) -> Result<()> {
        spec.validate()?;
        let std::collections::btree_map::Entry::Vacant(entry) =
            self.factories.entry((spec.profile, spec.epoch))
        else {
            return Err(Invalid("duplicate text analyzer"));
        };
        entry.insert(Arc::new(factory));
        Ok(())
    }

    /// Resolve an exact profile and epoch, with no version fallback.
    pub fn get(&self, spec: &AnalyzerSpec) -> Result<TextAnalyzer> {
        spec.validate()?;
        let factory = self
            .factories
            .get(&(spec.profile.clone(), spec.epoch))
            .ok_or(Invalid("unregistered text analyzer profile or epoch"))?;
        Ok(factory())
    }
}
