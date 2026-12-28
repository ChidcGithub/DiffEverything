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

static int copy_section(Reader *reader, void **out, size_t *out_len) {
  const unsigned char *src = NULL;
  size_t len = 0;
  if (!take_section(reader, &src, &len)) {
    return 0;
  }
  *out_len = len;
  if (len == 0) {
    *out = NULL;
    return 1;
  }
  void *dst = malloc(len);
  if (!dst) {
    return 0;
  }
  memcpy(dst, src, len);
  *out = dst;
  return 1;
}

static void free_string_table(char **items, uint32_t count) {
  if (!items) {
    return;
  }
  for (uint32_t i = 0; i < count; i++) {
    free(items[i]);
  }
  free(items);
}

static int read_string_table(Reader *reader, char ***out_items, uint32_t *out_count) {
  uint32_t count = 0;
  if (!read_u32(reader, &count)) {
    return 0;
  }
  // Every entry needs at least its 4-byte length code. Reject impossible
  // counts before allocating the pointer table.
  if ((size_t)count > (reader->len - reader->pos) / 4) {
    return 0;
  }
  char **items = count ? (char **)calloc((size_t)count, sizeof(char *)) : NULL;
  if (count && !items) {
    return 0;
  }
  for (uint32_t i = 0; i < count; i++) {
    uint32_t code = 0;
    if (!read_u32(reader, &code)) {
      goto fail;
    }
    if (code == 0) {
      items[i] = NULL;
      continue;
    }
    size_t len = (size_t)code - 1;
    if (len > reader->len - reader->pos) {
      goto fail;
    }
    char *text = (char *)malloc(len + 1);
    if (!text) {
      goto fail;
    }
    memcpy(text, reader->data + reader->pos, len);
    text[len] = '\0';
    reader->pos += len;
    items[i] = text;
  }
  *out_items = items;
  *out_count = count;
  return 1;

fail:
  free_string_table(items, count);
  return 0;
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

  void *parse_table = NULL;
  void *small_parse_table = NULL;
  void *small_parse_table_map = NULL;
  void *parse_actions = NULL;
  char **symbol_names = NULL;
  uint32_t symbol_name_count = 0;
  char **field_names = NULL;
  uint32_t field_name_count = 0;
  void *field_map_slices = NULL;
  void *field_map_entries = NULL;
  void *symbol_metadata = NULL;
  void *public_symbol_map = NULL;
  void *alias_map = NULL;
  void *alias_sequences = NULL;
  void *lex_modes = NULL;
  void *primary_state_ids = NULL;
  char *name = NULL;
  void *reserved_words = NULL;
  void *supertype_symbols = NULL;
  void *supertype_map_slices = NULL;
  void *supertype_map_entries = NULL;
  void *external_scanner_states = NULL;
  void *external_scanner_symbol_map = NULL;
  TSLanguage *language = NULL;
  size_t section_len = 0;

  if (!copy_section(&reader, &parse_table, &section_len) ||
      !copy_section(&reader, &small_parse_table, &section_len) ||
      !copy_section(&reader, &small_parse_table_map, &section_len) ||
      !copy_section(&reader, &parse_actions, &section_len)) {
    goto fail;
  }
  if (!read_string_table(&reader, &symbol_names, &symbol_name_count)) {
    goto fail;
  }
  if (!read_string_table(&reader, &field_names, &field_name_count)) {
    goto fail;
  }
  if (!copy_section(&reader, &field_map_slices, &section_len) ||
      !copy_section(&reader, &field_map_entries, &section_len) ||
      !copy_section(&reader, &symbol_metadata, &section_len) ||
      !copy_section(&reader, &public_symbol_map, &section_len) ||
      !copy_section(&reader, &alias_map, &section_len) ||
      !copy_section(&reader, &alias_sequences, &section_len) ||
      !copy_section(&reader, &lex_modes, &section_len) ||
      !copy_section(&reader, &primary_state_ids, &section_len)) {
    goto fail;
  }

  const unsigned char *name_src = NULL;
  size_t name_len = 0;
  if (!take_section(&reader, &name_src, &name_len) || name_len == SIZE_MAX) {
    goto fail;
  }
  name = (char *)malloc(name_len + 1);
  if (!name) {
    goto fail;
  }
  memcpy(name, name_src, name_len);
  name[name_len] = '\0';

  if (!copy_section(&reader, &reserved_words, &section_len) ||
      !copy_section(&reader, &supertype_symbols, &section_len) ||
      !copy_section(&reader, &supertype_map_slices, &section_len) ||
      !copy_section(&reader, &supertype_map_entries, &section_len) ||
      !copy_section(&reader, &external_scanner_states, &section_len) ||
      !copy_section(&reader, &external_scanner_symbol_map, &section_len)) {
    goto fail;
  }

  if (reader.pos != reader.len) {
    goto fail;
  }

  language = (TSLanguage *)calloc(1, sizeof(TSLanguage));
  if (!language) {
    goto fail;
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
  (void)section_len;
  return language;

fail:
  free(language);
  free(name);
  free(parse_table);
  free(small_parse_table);
  free(small_parse_table_map);
  free(parse_actions);
  free_string_table(symbol_names, symbol_name_count);
  free_string_table(field_names, field_name_count);
  free(field_map_slices);
  free(field_map_entries);
  free(symbol_metadata);
  free(public_symbol_map);
  free(alias_map);
  free(alias_sequences);
  free(lex_modes);
  free(primary_state_ids);
  free(reserved_words);
  free(supertype_symbols);
  free(supertype_map_slices);
  free(supertype_map_entries);
  free(external_scanner_states);
  free(external_scanner_symbol_map);
  return NULL;
}
