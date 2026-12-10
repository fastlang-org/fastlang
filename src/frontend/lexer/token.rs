use std::sync::{Mutex, OnceLock};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct FileId(pub u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct ExpnId(pub u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct SyntaxContext(pub u32);

impl SyntaxContext {
    pub const ROOT: Self = Self(0);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Span {
    pub file: FileId,
    pub lo: u32,
    pub hi: u32,
    pub ctxt: SyntaxContext,
}

impl Span {
    pub const DUMMY: Self = Self {
        file: FileId(0),
        lo: 0,
        hi: 0,
        ctxt: SyntaxContext::ROOT,
    };

    pub const fn new(file: FileId, lo: u32, hi: u32) -> Self {
        Self {
            file,
            lo,
            hi,
            ctxt: SyntaxContext::ROOT,
        }
    }

    pub const fn with_ctxt(self, ctxt: SyntaxContext) -> Self {
        Self { ctxt, ..self }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExpansionInfo {
    pub call_site: Span,
    pub def_site: Span,
}

#[derive(Default)]
struct HygieneTables {
    expansions: Vec<ExpansionInfo>,
    contexts: Vec<Vec<ExpnId>>,
}

static HYGIENE: OnceLock<Mutex<HygieneTables>> = OnceLock::new();

fn hygiene() -> &'static Mutex<HygieneTables> {
    HYGIENE.get_or_init(|| Mutex::new(HygieneTables::default()))
}

pub fn intern_context(marks: &[ExpnId]) -> SyntaxContext {
    if marks.is_empty() {
        return SyntaxContext::ROOT;
    }
    let mut tables = hygiene().lock().expect("hygiene table lock poisoned");
    if let Some(index) = tables
        .contexts
        .iter()
        .position(|existing| existing == marks)
    {
        return SyntaxContext(index as u32 + 1);
    }
    tables.contexts.push(marks.to_vec());
    SyntaxContext(tables.contexts.len() as u32)
}

pub fn context_marks(context: SyntaxContext) -> Vec<ExpnId> {
    if context == SyntaxContext::ROOT {
        return Vec::new();
    }
    hygiene()
        .lock()
        .ok()
        .and_then(|tables| tables.contexts.get(context.0 as usize - 1).cloned())
        .unwrap_or_default()
}

pub fn apply_mark(context: SyntaxContext, mark: ExpnId) -> SyntaxContext {
    let mut marks = context_marks(context);
    marks.push(mark);
    intern_context(&marks)
}

pub fn register_expansion(call_site: Span, def_site: Span) -> ExpnId {
    let mut tables = hygiene().lock().expect("hygiene table lock poisoned");
    let id = ExpnId(tables.expansions.len() as u32 + 1);
    tables.expansions.push(ExpansionInfo {
        call_site,
        def_site,
    });
    id
}

pub fn expansion_info(id: ExpnId) -> Option<ExpansionInfo> {
    if id.0 == 0 {
        return None;
    }
    hygiene()
        .lock()
        .ok()?
        .expansions
        .get(id.0 as usize - 1)
        .copied()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delim {
    Parenthesis,
    Brace,
    Bracket,
    None,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TokenTree {
    Token(Token),
    Group {
        delim: Delim,
        stream: TokenStream,
        span: Span,
    },
    RawText {
        content: String,
        span: Span,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct TokenStream {
    pub trees: Vec<TokenTree>,
    pub span: Span,
    pub source_text: String,
}

impl TokenStream {
    pub fn empty(span: Span) -> Self {
        Self {
            trees: Vec::new(),
            span,
            source_text: String::new(),
        }
    }

    pub fn as_str(&self) -> String {
        if !self.source_text.is_empty() {
            return self.source_text.clone();
        }
        self.trees
            .iter()
            .map(TokenTree::as_str)
            .collect::<Vec<_>>()
            .join(" ")
    }

    pub fn len(&self) -> usize {
        self.trees.len()
    }
    pub fn is_empty(&self) -> bool {
        self.trees.is_empty()
    }
}

impl TokenTree {
    pub fn as_str(&self) -> String {
        match self {
            Self::Token(token) => token.kind.as_str().to_string(),
            Self::RawText { content, .. } => content.clone(),
            Self::Group { delim, stream, .. } => {
                let (open, close) = match delim {
                    Delim::Parenthesis => ("(", ")"),
                    Delim::Brace => ("{", "}"),
                    Delim::Bracket => ("[", "]"),
                    Delim::None => ("", ""),
                };
                format!("{}{}{}", open, stream.as_str(), close)
            }
        }
    }
}

#[derive(Debug, PartialEq, Clone)]
pub enum TokenKind {
    // 1. Data Types
    Int(i128),
    UInt(u128),
    Float(f64),
    String(String),
    UString(String),
    Char(char),
    UChar(u32),
    Identifier(String),
    Bool(bool),
    //we will make Str and Array as a primitive type
    // 2. Keywords
    //Let,      // let   we will remove let to make the syntax more simple
    Const,    // const
    If,       // if
    Else,     // else
    Match,    // match
    For,      // for
    In,       // in
    While,    // while
    Do,       // do
    Loop,     // loop
    Break,    // break
    Continue, // continue
    Return,   // return
    Fn,       // fn
    Del,      // del

    Constructor, // constructor
    Extends,     // extends
    Super,       // super

    Import,      // import
    Extern,      // extern
    As,          // as
    Define,      // define
    Abstract,    // abstract
    Virtual,     // virtual
    TypeMachine, // machine
    New,         // new

    This,   // this
    Global, // global

    Try,   // try
    Catch, // catch
    Throw, // throw

    //new meta
    Leave,                    // leave
    Yield,                    // yield
    Goto,                     // goto
    LabelName(String),        // label_name  @string
    TemplateText(String),     // Raw template text inside foreign blocks
    TokenStream(TokenStream), // Balanced raw token trees from #{...}
    RawText { content: String, span: Span },
    Unknown { text: String, span: Span }, // Unrecognized text within a TokenStream block
    // comments
    MultiLineComment,
    InlineComment,

    // 3. Built-in Types

    // Primitives
    TypeInt(u8),   // int, int8, int16, int32, int64, int128
    TypeUInt(u8),  // uint, uint8, uint16, uint32, uint64, uint128, byte
    TypeUSize,     // usize
    TypeISize,     // isize
    TypeFloat(u8), // float, float32, float64, float128
    TypeChar,      // char
    TypeUChar,     // uchar
    TypeStr,       // str
    TypeUStr,      // ustr
    TypeBool,      // bool
    TypeVoid,      // void
    TypeType,      // type
    Undefined,     // undefined
    Using,         // using
    //the mabeuptype is removed and we will add a alternative for it as a ast node if we need it
    // but i don't think so

    // built-in fn
    TypeBluePrint, // blueprint  //* with objects
    // blueprint support
    Impl, // impl
    //scopes types
    TypeObject,   // object    //* with oop scopes and custom
    TypeStruct,   // struct
    TypeBlock,    // block
    TypeMacro,    // macro
    TypeClass,    // class
    TypeEnum,     // enum
    TypeFn,       // Fn
    TypeLambda,   // lambda
    TypeFunction, // function
    TypeNumber,   // number, num
    TypeUnknown,  // unknown
    TypeAuto,     // auto
    //scopes fields
    Init,      // init for getting constructor   //* with  oop scopes and custom
    Static,    // static    //* with  oop scopes and custom
    Public,    // public    //* with  class and struct and  custom and scope
    Private,   // private   //* with  class and struct and  custom and scope
    Protected, // protected //* with  class and struct and  custom and scope
    Handle,    // handle    //* with all meta-block: handle.<flag> -> { ... }
    Share,     // share

    // 4. Operators / punctuation
    Assign,   // =
    Arrow,    // ->
    FatArrow, // =>
    Dot,      // .
    Not,      // !
    Plus,     // +
    Minus,    // -
    Multiply, // *
    Divide,   // /

    PlusPlus,    // ++
    MinusMinus,  // --
    PlusAssign,  // +=
    MinusAssign, // -=
    MulAssign,   // *=
    DivAssign,   // /=
    DotDotDot,   // ...
    DotDot,      //..
    DashDot,     // -.
    Mod,         // %
    ModAssign,   // %=
    Underscore,  // _

    // logical
    And,  // && or and
    Or,   // || or or
    Pipe, // |

    // Relational
    Eq,        // ==
    NotEq,     // !=
    Greater,   // >
    Less,      // <
    GreaterEq, // >=
    LessEq,    // <=

    Ampersand,  // &
    At,         // @
    Caret,      // ^ (bitwise XOR or exponent)
    ShiftLeft,  // <<
    ShiftRight, // >>

    //not used yet
    Hash,       //#  we will use it in future update for hex and colors
    DollarSign, //$
    Tilde,      //~

    // Symbols
    LParen,       // (
    RParen,       // )
    LBrace,       // {
    RBrace,       // }
    DoubleLBrace, // {{
    DoubleRBrace, // }}
    LBracket,     // [
    RBracket,     // ]
    Colon,        // :
    DoubleColon,  // ::
    Walrus,       // :=
    Comma,        // ,
    SemiColon,    // ;
    Question,     // ?

    EOF,
    Error(String), // lexical error with a human-readable message; scanning continues
                   // afterward so the parser can still synchronize() and report more errors.
}
impl TokenKind {
    pub fn as_str(&self) -> &str {
        match self {
            TokenKind::Int(_) => "int",
            TokenKind::UInt(_) => "uint",
            TokenKind::Float(_) => "float",
            TokenKind::String(_) => "str",
            TokenKind::UString(_) => "ustr",
            TokenKind::TypeStr => "str",
            TokenKind::TypeUStr => "ustr",
            TokenKind::Char(_) => "char",
            TokenKind::UChar(_) => "uchar",
            TokenKind::Identifier(v) => v,
            TokenKind::Bool(_) => "bool",
            TokenKind::Const => "const",
            TokenKind::If => "if",
            TokenKind::Else => "else",
            TokenKind::Match => "match",
            TokenKind::Loop => "loop",
            TokenKind::While => "while",
            TokenKind::Break => "break",
            TokenKind::Continue => "continue",
            TokenKind::Return => "return",
            TokenKind::Fn => "fn",
            TokenKind::Del => "del",
            TokenKind::Extends => "extends",
            TokenKind::Super => "super",
            TokenKind::Import => "import",
            TokenKind::Extern => "extern",
            TokenKind::As => "as",
            TokenKind::Define => "define",
            TokenKind::Abstract => "abstract",
            TokenKind::Virtual => "virtual",
            TokenKind::TypeMachine => "machine",
            TokenKind::New => "new",
            TokenKind::This => "this",
            TokenKind::Global => "global",
            TokenKind::Try => "try",
            TokenKind::Catch => "catch",
            TokenKind::Throw => "throw",
            TokenKind::Leave => "leave",
            TokenKind::Yield => "yield",
            TokenKind::Goto => "goto",
            TokenKind::LabelName(v) => v,
            TokenKind::TemplateText(v) => v,
            TokenKind::TokenStream(_) => "TokenStream",
            TokenKind::RawText { content, .. } => content,
            TokenKind::Unknown { text, .. } => text,
            TokenKind::TypeClass => "class",
            TokenKind::TypeMacro => "macro",
            TokenKind::TypeEnum => "enum",
            TokenKind::TypeLambda => "lambda",
            TokenKind::Handle => "handle",
            TokenKind::Share => "share",
            TokenKind::Private => "private",
            TokenKind::Protected => "protected",
            TokenKind::Public => "public",
            TokenKind::Static => "static",
            TokenKind::Init => "init",
            TokenKind::TypeBluePrint => "blueprint",
            TokenKind::Constructor => "constructor",
            TokenKind::TypeType => "type",
            TokenKind::Assign => "=",
            TokenKind::Arrow => "->",
            TokenKind::FatArrow => "=>",
            TokenKind::Dot => ".",
            TokenKind::DashDot => "-.",
            TokenKind::Not => "!",
            TokenKind::Plus => "+",
            TokenKind::Minus => "-",
            TokenKind::Multiply => "*",
            TokenKind::Divide => "/",
            TokenKind::PlusAssign => "+=",
            TokenKind::MinusAssign => "-=",
            TokenKind::MulAssign => "*=",
            TokenKind::DivAssign => "/=",
            TokenKind::Mod => "%",
            TokenKind::ModAssign => "%=",
            TokenKind::LBrace => "{",
            TokenKind::RBrace => "}",
            TokenKind::DoubleLBrace => "{{",
            TokenKind::DoubleRBrace => "}}",
            TokenKind::LBracket => "[",
            TokenKind::RBracket => "]",
            TokenKind::LParen => "(",
            TokenKind::RParen => ")",
            TokenKind::Eq => "==",
            TokenKind::NotEq => "!=",
            TokenKind::Less => "<",
            TokenKind::Greater => ">",
            TokenKind::GreaterEq => ">=",
            TokenKind::LessEq => "<=",
            TokenKind::And => "and",
            TokenKind::Or => "or",
            TokenKind::Pipe => "|",
            TokenKind::Caret => "^",
            TokenKind::ShiftLeft => "<<",
            TokenKind::ShiftRight => ">>",
            TokenKind::Hash => "#",
            TokenKind::At => "@",
            TokenKind::Underscore => "_",
            TokenKind::Walrus => ":=",
            TokenKind::Undefined => "undefined",
            TokenKind::Comma => ",",
            TokenKind::SemiColon => ";",
            TokenKind::Question => "?",
            TokenKind::TypeAuto => "auto",
            TokenKind::Error(v) => v,
            _ => "error",
        }
    }
    /// Returns the source keyword string for type tokens.
    /// Mirrors `as_str` but covers the built-in type variants that the main
    /// `as_str` falls through to the `_ => "error"` arm.
    pub fn type_keyword(&self) -> Option<&str> {
        match self {
            TokenKind::TypeAuto => Some("auto"),
            TokenKind::TypeInt(_) => Some("int"),
            TokenKind::TypeUInt(_) => Some("uint"),
            TokenKind::TypeUSize => Some("usize"),
            TokenKind::TypeISize => Some("isize"),
            TokenKind::TypeFloat(_) => Some("float"),
            TokenKind::TypeType => Some("type"),
            TokenKind::TypeBool => Some("bool"),
            TokenKind::TypeChar => Some("char"),
            TokenKind::TypeUChar => Some("uchar"),
            TokenKind::TypeStr => Some("str"),
            TokenKind::TypeUStr => Some("ustr"),
            TokenKind::TypeVoid => Some("void"),
            TokenKind::TypeFn => Some("Fn"),
            TokenKind::TypeFunction => Some("function"),
            TokenKind::TypeObject => Some("object"),
            TokenKind::TypeNumber => Some("number"),
            TokenKind::Using => Some("using"),
            _ => None,
        }
    }
}
/// A token plus the source position where it *starts*. Position is captured
/// before any of the token's characters are consumed, so it points at the
/// first character of the lexeme, not the character after it.
#[derive(Debug, Clone)]
pub struct Token {
    pub kind: TokenKind,
    pub line: usize,
    pub column: usize,
    pub span: Span,
}

impl PartialEq for Token {
    fn eq(&self, other: &Self) -> bool {
        self.kind == other.kind && self.line == other.line && self.column == other.column
    }
}

impl Token {
    pub fn new(kind: TokenKind, line: usize, column: usize) -> Self {
        Token {
            kind,
            line,
            column,
            span: Span::DUMMY,
        }
    }

    pub fn with_span(kind: TokenKind, line: usize, column: usize, span: Span) -> Self {
        Token {
            kind,
            line,
            column,
            span,
        }
    }
}
