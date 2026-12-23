#include "runtime.h"

#include <stdint.h>
#include <stdlib.h>
#include <string.h>

typedef struct {
  const unsigned char *data;
  size_t len;
  size_t pos;
} Reader;

static int read_u32(Reader *reader, uint32_t *out) {
  if (reader->len - reader->pos < 4) {
    return 0;
  }
  const unsigned char *p = reader->data + reader->pos;
  *out = (uint32_t)p[0] | ((uint32_t)p[1] << 8) | ((uint32_t)p[2] << 16) |
         ((uint32_t)p[3] << 24);
  reader->pos += 4;
  return 1;
}

static int take_section(Reader *reader, const unsigned char **out, size_t *out_len) {
  uint32_t len = 0;
  if (!read_u32(reader, &len) || (size_t)len > reader->len - reader->pos) {
    return 0;
  }
  *out = reader->data + reader->pos;
  *out_len = (size_t)len;
  reader->pos += (size_t)len;
  return 1;
}

static void *copy_section(Reader *reader, size_t *out_len) {
  const unsigned char *src = NULL;
  size_t len = 0;
  if (!take_section(reader, &src, &len)) {
    return NULL;
  }
  *out_len = len;
  if (len == 0) {
    return NULL;
  }
  void *dst = malloc(len);
  if (!dst) {
    return NULL;
  }
  memcpy(dst, src, len);
  return dst;
}

static int read_string_table(Reader *reader, char ***out_items, uint32_t *out_count) {
  uint32_t count = 0;
  if (!read_u32(reader, &count) || (size_t)count > reader->len) {
    return 0;
  }
  char **items = count ? (char **)calloc((size_t)count, sizeof(char *)) : NULL;
  if (count && !items) {
    return 0;
  }
  for (uint32_t i = 0; i < count; i++) {
    uint32_t code = 0;
    if (!read_u32(reader, &code)) {
      return 0;
    }
    if (code == 0) {
      items[i] = NULL;
      continue;
    }
    size_t len = (size_t)code - 1;
    if (len > reader->len - reader->pos) {
      return 0;
    }
    char *text = (char *)malloc(len + 1);
    if (!text) {
      return 0;
    }
    memcpy(text, reader->data + reader->pos, len);
    text[len] = '\0';
    reader->pos += len;
    items[i] = text;
  }
  *out_items = items;
  *out_count = count;
  return 1;
}

const TSLanguage *de_language_build(
    const unsigned char *blob,
    size_t len,
    const DeLangOps *ops) {
  if (!blob || !ops) {
    return NULL;
  }
  Reader reader = {blob, len, 0};
  uint32_t header[16];
  for (size_t i = 0; i < 16; i++) {
    if (!read_u32(&reader, &header[i])) {
      return NULL;
    }
  }
  if (header[0] != 0x31544544u || header[15] != 21u) {
    return NULL;
  }

  size_t lens[21];
  memset(lens, 0, sizeof(lens));

  void *parse_table = copy_section(&reader, &lens[0]);
  void *small_parse_table = copy_section(&reader, &lens[1]);
  void *small_parse_table_map = copy_section(&reader, &lens[2]);
  void *parse_actions = copy_section(&reader, &lens[3]);
  char **symbol_names = NULL;
  uint32_t symbol_name_count = 0;
  if (!read_string_table(&reader, &symbol_names, &symbol_name_count)) {
    return NULL;
  }
  char **field_names = NULL;
  uint32_t field_name_count = 0;
  if (!read_string_table(&reader, &field_names, &field_name_count)) {
    return NULL;
  }
  void *field_map_slices = copy_section(&reader, &lens[6]);
  void *field_map_entries = copy_section(&reader, &lens[7]);
  void *symbol_metadata = copy_section(&reader, &lens[8]);
  void *public_symbol_map = copy_section(&reader, &lens[9]);
  void *alias_map = copy_section(&reader, &lens[10]);
  void *alias_sequences = copy_section(&reader, &lens[11]);
  void *lex_modes = copy_section(&reader, &lens[12]);
  void *primary_state_ids = copy_section(&reader, &lens[13]);

  const unsigned char *name_src = NULL;
  size_t name_len = 0;
  if (!take_section(&reader, &name_src, &name_len)) {
    return NULL;
  }
  char *name = (char *)malloc(name_len + 1);
  if (!name) {
    return NULL;
  }
  memcpy(name, name_src, name_len);
  name[name_len] = '\0';

  void *reserved_words = copy_section(&reader, &lens[15]);
  void *supertype_symbols = copy_section(&reader, &lens[16]);
  void *supertype_map_slices = copy_section(&reader, &lens[17]);
  void *supertype_map_entries = copy_section(&reader, &lens[18]);
  void *external_scanner_states = copy_section(&reader, &lens[19]);
  void *external_scanner_symbol_map = copy_section(&reader, &lens[20]);

  if (reader.pos != reader.len) {
    return NULL;
  }

  TSLanguage *language = (TSLanguage *)calloc(1, sizeof(TSLanguage));
  if (!language) {
    return NULL;
  }
  language->abi_version = header[1];
  language->symbol_count = header[2];
  language->alias_count = header[3];
  language->token_count = header[4];
  language->external_token_count = header[5];
  language->state_count = header[6];
  language->large_state_count = header[7];
  language->production_id_count = header[8];
  language->field_count = header[9];
  language->max_alias_sequence_length = (uint16_t)header[10];
  language->parse_table = (const uint16_t *)parse_table;
  language->small_parse_table = (const uint16_t *)small_parse_table;
  language->small_parse_table_map = (const uint32_t *)small_parse_table_map;
  language->parse_actions = (const TSParseActionEntry *)parse_actions;
  language->symbol_names = (const char *const *)symbol_names;
  language->field_names = (const char *const *)field_names;
  language->field_map_slices = (const TSMapSlice *)field_map_slices;
  language->field_map_entries = (const TSFieldMapEntry *)field_map_entries;
  language->symbol_metadata = (const TSSymbolMetadata *)symbol_metadata;
  language->public_symbol_map = (const TSSymbol *)public_symbol_map;
  language->alias_map = (const uint16_t *)alias_map;
  language->alias_sequences = (const TSSymbol *)alias_sequences;
  language->lex_modes = (const void *)lex_modes;
  language->lex_fn = ops->lex_fn;
  language->keyword_lex_fn = ops->keyword_lex_fn;
  language->keyword_capture_token = (TSSymbol)header[11];
  language->external_scanner.states = (const bool *)external_scanner_states;
  language->external_scanner.symbol_map = (const TSSymbol *)external_scanner_symbol_map;
  language->external_scanner.create = ops->scanner_create;
  language->external_scanner.destroy = ops->scanner_destroy;
  language->external_scanner.scan = ops->scanner_scan;
  language->external_scanner.serialize = ops->scanner_serialize;
  language->external_scanner.deserialize = ops->scanner_deserialize;
  language->primary_state_ids = (const TSStateId *)primary_state_ids;
  language->name = name;
  language->reserved_words = (const TSSymbol *)reserved_words;
  language->max_reserved_word_set_size = (uint16_t)header[12];
  language->supertype_count = header[13];
  language->supertype_symbols = (const TSSymbol *)supertype_symbols;
  language->supertype_map_slices = (const TSMapSlice *)supertype_map_slices;
  language->supertype_map_entries = (const TSSymbol *)supertype_map_entries;
  language->metadata.major_version = (uint8_t)(header[14] & 0xffu);
  language->metadata.minor_version = (uint8_t)((header[14] >> 8) & 0xffu);
  language->metadata.patch_version = (uint8_t)((header[14] >> 16) & 0xffu);

  /* Silence unused-variable diagnostics for counts kept for debugging. */
  (void)symbol_name_count;
  (void)field_name_count;
  (void)lens;
  return language;
}
