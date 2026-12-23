#include "tree_sitter/parser.h"

typedef struct {
  bool (*lex_fn)(TSLexer *, TSStateId);
  bool (*keyword_lex_fn)(TSLexer *, TSStateId);
  void *(*scanner_create)(void);
  void (*scanner_destroy)(void *);
  bool (*scanner_scan)(void *, TSLexer *, const bool *);
  unsigned (*scanner_serialize)(void *, char *);
  void (*scanner_deserialize)(void *, const char *, unsigned);
} DeLangOps;

const TSLanguage *de_language_build(const unsigned char *blob, size_t len, const DeLangOps *ops);
