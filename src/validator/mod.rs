//! Syntax validation for documents, files and mod directories.

pub mod validation;

/// Human-readable parser identification included in validation responses.
pub const DEFAULT_PARSER_DESCRIPTION: &str = "jomini 0.39.3 text syntax (lossless, recovering)";

pub use validation::{
    ClosingEditJson, DiagnosticTotals, FileError, ModFileValidation, ParseFileArgs, ParseFileData,
    ParseFileOutline, ValidateModFilesArgs, ValidateModFilesData, ValidateSyntaxArgs,
    ValidateSyntaxData, ValidationSourceInfo, parse_file, validate_mod_files, validate_syntax,
};
