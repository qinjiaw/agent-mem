use crate::db::{HandoffRecord, MemoryRecord, SessionRecord, TurnRecord};
use crate::tokenizer::{tokenize_bilingual, BilingualCjkTokenizer, BILINGUAL_TOKENIZER_NAME};
use anyhow::{Context, Result};
use std::path::Path;
use tantivy::collector::TopDocs;
use tantivy::query::QueryParser;
use tantivy::schema::{
    Field, IndexRecordOption, Schema, TextFieldIndexing, TextOptions, Value, STORED, STRING,
};
use tantivy::{doc, Index, IndexWriter, ReloadPolicy, TantivyDocument, Term};

#[derive(Debug, Clone)]
pub struct TantivyHit {
    pub doc_uid: String,
    pub doc_kind: String, // memory | turn | handoff
    pub agent: String,
    pub layer: String,
    pub project: String,
    pub title: String,
    pub updated_at: String,
    pub body_preview: String,
    pub bm25_score: f32,
}

pub struct TantivyStore {
    index: Index,
    f_doc_uid: Field,
    f_doc_kind: Field,
    f_agent: Field,
    f_layer: Field,
    f_project: Field,
    f_title: Field,
    f_summary: Field,
    f_body: Field,
    f_tags: Field,
    f_updated_at: Field,
}

impl TantivyStore {
    pub fn open(dir: &Path) -> Result<Self> {
        std::fs::create_dir_all(dir)?;
        let (schema, fields) = Self::build_schema();
        let index = if dir.join("meta.json").is_file() {
            Index::open_in_dir(dir)
                .or_else(|_| {
                    let _ = std::fs::remove_dir_all(dir);
                    std::fs::create_dir_all(dir)?;
                    Index::create_in_dir(dir, schema.clone())
                })
                .with_context(|| format!("open tantivy index at {}", dir.display()))?
        } else {
            Index::create_in_dir(dir, schema.clone())
                .with_context(|| format!("create tantivy index at {}", dir.display()))?
        };
        index
            .tokenizers()
            .register(BILINGUAL_TOKENIZER_NAME, BilingualCjkTokenizer);

        Ok(Self {
            index,
            f_doc_uid: fields.0,
            f_doc_kind: fields.1,
            f_agent: fields.2,
            f_layer: fields.3,
            f_project: fields.4,
            f_title: fields.5,
            f_summary: fields.6,
            f_body: fields.7,
            f_tags: fields.8,
            f_updated_at: fields.9,
        })
    }

    fn build_schema() -> (
        Schema,
        (Field, Field, Field, Field, Field, Field, Field, Field, Field, Field),
    ) {
        let mut sb = Schema::builder();
        let text_indexing = TextFieldIndexing::default()
            .set_tokenizer(BILINGUAL_TOKENIZER_NAME)
            .set_index_option(IndexRecordOption::WithFreqsAndPositions);
        let text_indexed_stored = TextOptions::default()
            .set_indexing_options(text_indexing.clone())
            .set_stored();
        let text_indexed = TextOptions::default().set_indexing_options(text_indexing);

        let f_doc_uid = sb.add_text_field("doc_uid", STRING | STORED);
        let f_doc_kind = sb.add_text_field("doc_kind", STRING | STORED);
        let f_agent = sb.add_text_field("agent", STRING | STORED);
        let f_layer = sb.add_text_field("layer", STRING | STORED);
        let f_project = sb.add_text_field("project", text_indexed_stored.clone());
        let f_title = sb.add_text_field("title", text_indexed_stored.clone());
        let f_summary = sb.add_text_field("summary", text_indexed_stored.clone());
        let f_body = sb.add_text_field("body", text_indexed);
        let f_tags = sb.add_text_field("tags", text_indexed_stored.clone());
        let f_updated_at = sb.add_text_field("updated_at", STRING | STORED);

        (
            sb.build(),
            (
                f_doc_uid,
                f_doc_kind,
                f_agent,
                f_layer,
                f_project,
                f_title,
                f_summary,
                f_body,
                f_tags,
                f_updated_at,
            ),
        )
    }

    pub fn writer(&self) -> Result<IndexWriter> {
        Ok(self.index.writer(32_000_000)?)
    }

    pub fn index_memory(&self, w: &mut IndexWriter, m: &MemoryRecord) {
        let term = Term::from_field_text(self.f_doc_uid, &m.memory_uid);
        w.delete_term(term);
        let proj = if m.scope_projects.is_empty() {
            "global".to_string()
        } else {
            m.scope_projects.join(" ")
        };
        let tags = m.tags.join(" ");
        let preview = if !m.summary.is_empty() {
            m.summary.clone()
        } else {
            crate::redact::truncate_single_line(&m.content, 240)
        };
        let _ = w.add_document(doc!(
            self.f_doc_uid => m.memory_uid.clone(),
            self.f_doc_kind => "memory",
            self.f_agent => m.origin_agent.clone(),
            self.f_layer => m.layer.clone(),
            self.f_project => proj,
            self.f_title => m.title.clone(),
            self.f_summary => preview,
            self.f_body => m.content.clone(),
            self.f_tags => tags,
            self.f_updated_at => m.updated_at.clone(),
        ));
    }

    pub fn index_handoff(&self, w: &mut IndexWriter, h: &HandoffRecord) {
        let uid = format!("handoff:{}", h.handoff_id);
        w.delete_term(Term::from_field_text(self.f_doc_uid, &uid));
        let body = format!(
            "{}\n{}\n{}\n{}",
            h.goal, h.done_summary, h.blockers, h.next_steps
        );
        let _ = w.add_document(doc!(
            self.f_doc_uid => uid,
            self.f_doc_kind => "handoff",
            self.f_agent => h.from_agent.clone(),
            self.f_layer => format!("handoff_{}", h.status),
            self.f_project => h.project.clone(),
            self.f_title => h.title.clone(),
            self.f_summary => crate::redact::truncate_single_line(&h.goal, 220),
            self.f_body => body,
            self.f_tags => h.status.clone(),
            self.f_updated_at => h.updated_at.clone(),
        ));
    }

    pub fn index_session_turns(
        &self,
        w: &mut IndexWriter,
        sess: &SessionRecord,
        turns: &[TurnRecord],
    ) {
        // Group turns into compact chunks per session (max ~6 turns/chunk) to keep Tantivy fast and recall crisp
        let sess_doc_uid = format!("session:{}", sess.session_uid);
        w.delete_term(Term::from_field_text(self.f_doc_uid, &sess_doc_uid));

        // First index session-level document combining title + summary + first/last highlights
        let mut combined_body = String::new();
        for (i, t) in turns.iter().enumerate() {
            if i > 0 {
                combined_body.push('\n');
            }
            combined_body.push_str(&format!("[#{} {}] ", t.turn_index, t.role));
            combined_body.push_str(&crate::redact::truncate_chars(&t.content, 2400));
            if combined_body.len() > 48_000 {
                break;
            }
        }
        let preview = if !sess.summary.is_empty() {
            sess.summary.clone()
        } else if let Some(first) = turns.first() {
            crate::redact::truncate_single_line(&first.content, 220)
        } else {
            sess.title.clone()
        };
        let _ = w.add_document(doc!(
            self.f_doc_uid => sess_doc_uid,
            self.f_doc_kind => "session",
            self.f_agent => sess.agent.clone(),
            self.f_layer => "L1_session",
            self.f_project => sess.project.clone(),
            self.f_title => sess.title.clone(),
            self.f_summary => preview,
            self.f_body => combined_body,
            self.f_tags => sess.touched_files.join(" "),
            self.f_updated_at => sess.updated_at.clone(),
        ));
    }

    pub fn search(&self, query_text: &str, limit: usize) -> Result<Vec<TantivyHit>> {
        let tokens = tokenize_bilingual(query_text);
        if tokens.is_empty() {
            return Ok(Vec::new());
        }
        let safe_query = tokens.join(" ");
        let reader = self
            .index
            .reader_builder()
            .reload_policy(ReloadPolicy::Manual)
            .try_into()?;
        let searcher = reader.searcher();

        let mut parser = QueryParser::for_index(
            &self.index,
            vec![self.f_title, self.f_summary, self.f_body, self.f_tags, self.f_project],
        );
        parser.set_field_boost(self.f_title, 3.0);
        parser.set_field_boost(self.f_summary, 2.2);
        parser.set_field_boost(self.f_tags, 2.0);
        parser.set_field_boost(self.f_project, 1.5);
        parser.set_field_boost(self.f_body, 1.0);

        let query = parser
            .parse_query_lenient(&safe_query)
            .0;
        let top_docs = searcher.search(&query, &TopDocs::with_limit(limit))?;

        let mut hits = Vec::with_capacity(top_docs.len());
        for (score, addr) in top_docs {
            let doc: TantivyDocument = searcher.doc(addr)?;
            let get_str = |f: Field| -> String {
                doc.get_first(f)
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string()
            };
            hits.push(TantivyHit {
                doc_uid: get_str(self.f_doc_uid),
                doc_kind: get_str(self.f_doc_kind),
                agent: get_str(self.f_agent),
                layer: get_str(self.f_layer),
                project: get_str(self.f_project),
                title: get_str(self.f_title),
                updated_at: get_str(self.f_updated_at),
                body_preview: get_str(self.f_summary),
                bm25_score: score,
            });
        }
        Ok(hits)
    }

    pub fn doc_count(&self) -> Result<u64> {
        let reader = self
            .index
            .reader_builder()
            .reload_policy(ReloadPolicy::Manual)
            .try_into()?;
        Ok(reader.searcher().num_docs())
    }
}
