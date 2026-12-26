//! `kura-ai`: Hardened local resume parsing, rule & employment matching, NFKC grounding,
//! conversation fingerprinting, and open-source BYOK OpenAI-compatible AI client.

pub mod employment;
pub mod greeting;
pub mod llm;
pub mod matching;
pub mod prompts;
pub mod resume;
pub mod review;
pub mod source_text;

pub use employment::{employment_rejection, requested_type};
pub use greeting::{
    greeting_input_hash, reply_request_config, validate_greeting_evidence,
    validate_zhaopin_greeting,
};
pub use llm::{
    from_types_profile, is_valid_model_id, resolve_base_url, to_types_profile, KeyStatus, KeyStore,
    OpenAiCompatClient, DEFAULT_BASE_URL, MAX_RESPONSE_BYTES,
};
pub use matching::{
    evaluate_batch, evaluate_match, normalized_keyword_text, reject_reason,
    required_keyword_present, Rejection,
};
pub use resume::{
    clean_text, decode_base64_strict, extract_docx, extract_pdf, extract_resume,
    extract_resume_bytes, extract_txt, ResumeDocument, ResumeError, ResumeProfile, ResumeSnapshot,
    ResumeState, ResumeStore,
};
pub use review::{
    build_review_request_payload, business_enabled, failure_reason, targets, title_rejection,
    validate_business_decision, validate_review_response, validate_targets, BusinessDecision,
    BusinessEvidence, BusinessRuleInput, InvalidJobReview, JobDecision,
};
pub use source_text::{compact, py_json_dumps, readable, sha256_hex, utf16_len};
