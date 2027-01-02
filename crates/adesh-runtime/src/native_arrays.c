/* Arrays of numbers and booleans for programs that use nothing else of the
 * runtime; see src/backends/native/uncaught.rs, which decides that.
 *
 * Compiled code is the same as with the runtime: it reads the header that
 * typed_array.rs describes, and calls these functions in place of those of
 * words.rs where a header does not match or an index is out of range. Nothing
 * can catch an error in such a program, so an error ends it here.
 *
 * Only one thread runs. Headers are never freed, and a handle is never given
 * out twice, so an address that compiled code kept either belongs to the array
 * in its variable or matches no handle. */
#if defined(__linux__) && defined(__x86_64__)
#include <stddef.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

__attribute__((noreturn)) void aot_report_uncaught_text(const char *message);
uint32_t adesh_native_float_text(double value, char *text);

/* `words::kind` and `words::form`. */
enum { KIND_INT = 3, KIND_I64 = 4, KIND_F64 = 12, KIND_BOOL = 14, KIND_DECLARED_F64 = 16 };
enum { FORM_WORD = 0, FORM_F64_BITS = 1, FORM_INT = 5 };

/* What an element is. The first three are also what compiled code asks for. */
enum { INTEGER = 0, DOUBLE = 1, BOOLEAN = KIND_BOOL };
/* Elements of several types: `tags` has the one of each. */
enum { MIXED = 255 };

typedef struct array_header {
    /* Read and written by compiled code. */
    void *data;
    size_t length;
    size_t room;
    size_t stride;
    size_t alignment;
    void *drop;
    uint64_t handle;
    /* Ours. */
    uint8_t *tags;
    size_t owners;
    struct array_header *next;
    uint8_t type;
} array_header;

_Static_assert(offsetof(array_header, length) == 8, "offset in compiled code");
_Static_assert(offsetof(array_header, room) == 16, "offset in compiled code");
_Static_assert(offsetof(array_header, handle) == 48, "offset in compiled code");

#define NO_HANDLE UINT64_MAX
#define OWNER_TAG UINT64_C(0x5000000000000000)

static array_header no_array = {.handle = NO_HANDLE};
static array_header *unused;
/* The arrays that exist, by the last digits of their handle. */
static array_header **table;
static size_t table_size;
static size_t table_used;
static uint64_t handles;

/* Add `text` to `message` at `length`; returns the new length. */
static size_t append(char *message, size_t length, const char *text) {
    while (*text != '\0') {
        message[length++] = *text++;
    }
    message[length] = '\0';
    return length;
}

__attribute__((noreturn)) static void out_of_memory(size_t size) {
    char digits[24];
    char *first = digits + sizeof(digits) - 1;
    *first = '\0';
    do {
        *--first = (char)('0' + size % 10);
        size /= 10;
    } while (size != 0);
    char message[64];
    size_t length = append(message, 0, "memory allocation of ");
    length = append(message, length, first);
    length = append(message, length, " bytes failed\n");
    const ssize_t written = write(STDERR_FILENO, message, length);
    (void)written;
    abort();
}

static void *allocate(void *old, size_t count, size_t size) {
    if (size != 0 && count > PTRDIFF_MAX / size) {
        aot_report_uncaught_text("capacity overflow");
    }
    void *const memory = realloc(old, count * size != 0 ? count * size : 1);
    if (memory == NULL) {
        out_of_memory(count * size);
    }
    return memory;
}

/* Where the array of `handle` is in the table, or a free place. */
static size_t place_of(uint64_t handle) {
    size_t place = handle & (table_size - 1);
    while (table[place] != NULL && table[place]->handle != handle) {
        place = (place + 1) & (table_size - 1);
    }
    return place;
}

static array_header *find(uint64_t handle) {
    return table_size != 0 && handle != NO_HANDLE ? table[place_of(handle)] : NULL;
}

static void enter(array_header *array) {
    if (table_used * 2 >= table_size) {
        array_header **const old = table;
        const size_t old_size = table_size;
        table_size = old_size != 0 ? old_size * 2 : 16;
        table = calloc(table_size, sizeof(*table));
        if (table == NULL) {
            out_of_memory(table_size * sizeof(*table));
        }
        for (size_t i = 0; i < old_size; ++i) {
            if (old[i] != NULL) {
                table[place_of(old[i]->handle)] = old[i];
            }
        }
        free(old);
    }
    table[place_of(array->handle)] = array;
    ++table_used;
}

static void leave(uint64_t handle) {
    size_t hole = place_of(handle);
    table[hole] = NULL;
    --table_used;
    /* Close the gap for those that had to go further. */
    for (size_t at = (hole + 1) & (table_size - 1); table[at] != NULL; at = (at + 1) & (table_size - 1)) {
        array_header *const moved = table[at];
        table[at] = NULL;
        table[place_of(moved->handle)] = moved;
    }
}

static size_t stride_of(uint8_t type) {
    return type == BOOLEAN ? 1 : 8;
}

static array_header *new_header(uint8_t type) {
    array_header *header = unused;
    if (header != NULL) {
        unused = header->next;
    } else {
        header = allocate(NULL, 1, sizeof(*header));
    }
    *header = (array_header){.type = type, .stride = stride_of(type), .alignment = stride_of(type), .owners = 1};
    return header;
}

/* No variable matches the header from here on. */
static void retire(array_header *header) {
    header->data = NULL;
    header->length = 0;
    header->room = 0;
    header->handle = NO_HANDLE;
    header->next = unused;
    unused = header;
}

static uint64_t word_at(const array_header *array, size_t position) {
    return array->stride == 1 ? ((const uint8_t *)array->data)[position] : ((const uint64_t *)array->data)[position];
}

static uint8_t type_at(const array_header *array, size_t position) {
    return array->type == MIXED ? array->tags[position] : array->type;
}

static void put(array_header *array, size_t position, uint64_t word, uint8_t type) {
    if (array->stride == 1) {
        ((uint8_t *)array->data)[position] = (uint8_t)word;
    } else {
        ((uint64_t *)array->data)[position] = word;
    }
    if (array->type == MIXED) {
        array->tags[position] = type;
    }
}

static void reserve(array_header *array, size_t room) {
    if (room <= array->room) {
        return;
    }
    const size_t least = array->stride == 1 ? 32 : 4;
    room = room < array->room * 2 ? array->room * 2 : room;
    room = room < least ? least : room;
    array->data = allocate(array->data, room, array->stride);
    if (array->type == MIXED) {
        array->tags = allocate(array->tags, room, 1);
    }
    array->room = room;
}

/* Give `array` elements of `type`. Compiled code that knows the old header has
 * to ask for the new one. */
static array_header *change_type(array_header *array, uint8_t type) {
    array_header *const changed = new_header(type);
    reserve(changed, array->length);
    for (size_t i = 0; i < array->length; ++i) {
        put(changed, i, word_at(array, i), type_at(array, i));
    }
    changed->length = array->length;
    changed->owners = array->owners;
    changed->handle = array->handle;
    table[place_of(array->handle)] = changed;
    free(array->data);
    free(array->tags);
    array->tags = NULL;
    retire(array);
    return changed;
}

static array_header *with_type(array_header *array, uint8_t type) {
    if (array->type == type || array->type == MIXED) {
        return array;
    }
    return change_type(array, array->length == 0 ? type : MIXED);
}

static uint8_t type_of_kind(uint64_t kind) {
    return kind == KIND_BOOL ? BOOLEAN : kind == KIND_F64 || kind == KIND_DECLARED_F64 ? DOUBLE : INTEGER;
}

static uint64_t double_bits(double value) {
    uint64_t bits;
    memcpy(&bits, &value, sizeof(bits));
    return bits;
}

static double bits_double(uint64_t bits) {
    double value;
    memcpy(&value, &bits, sizeof(value));
    return value;
}

/* `words::to_declared` of a float. */
static uint64_t integer_of(double value) {
    const double limit = 9223372036854775808.0; /* 2^63 */
    if (value >= -limit && value < limit && value == (double)(int64_t)value) {
        return (uint64_t)(int64_t)value;
    }
    /* Every number beyond the limit is whole. Those beyond 2^100 do not fit in
     * what the runtime compares. */
    const double most = 1267650600228229401496703205376.0;
    const int is_whole = (value >= limit && value <= most) || (value < -limit && value >= -most);
    char number[400];
    const uint32_t length = adesh_native_float_text(value, number);
    /* A message shows a whole float without its `.0`. */
    if (length > 2 && number[length - 2] == '.' && number[length - 1] == '0') {
        number[length - 2] = '\0';
    }
    char message[480];
    const size_t start = append(message, 0, is_whole ? "Value " : "i64 requires an integer, got ");
    const size_t end = append(message, start, number);
    append(message, end, is_whole ? " out of range for i64" : "");
    aot_report_uncaught_text(message);
}

/* One element and its kind, `words::Step`. */
typedef struct {
    uint64_t word;
    uint64_t kind;
} array_step;

/* All of one type. */
uint64_t aot_plain_make_array(const array_step *elements, uint64_t length) {
    const uint8_t type = length != 0 ? type_of_kind(elements[0].kind) : INTEGER;
    array_header *const array = new_header(type);
    reserve(array, length);
    for (size_t i = 0; i < length; ++i) {
        put(array, i, type == BOOLEAN ? elements[i].word != 0 : elements[i].word, type);
    }
    array->length = length;
    array->handle = OWNER_TAG | ++handles;
    enter(array);
    return array->handle;
}

/* The elements as `type_name`, in the same array if they have that type. */
uint64_t aot_plain_array_to_dynamic(uint64_t handle, const char *type_name) {
    array_header *const array = find(handle);
    const uint8_t type = type_name[0] == 'i' ? INTEGER : type_name[0] == 'f' ? DOUBLE : BOOLEAN;
    if (array == NULL || array->type == type || array->length == 0 || type == BOOLEAN) {
        return handle;
    }
    array_header *const converted = new_header(type);
    reserve(converted, array->length);
    for (size_t i = 0; i < array->length; ++i) {
        uint64_t word = word_at(array, i);
        const uint8_t old = type_at(array, i);
        if (old != type) {
            if (type == INTEGER || old == BOOLEAN) {
                aot_report_uncaught_text(type == INTEGER ? "value is out of range for i64" : "value is out of range for f64");
            }
            word = double_bits((double)(int64_t)word);
        }
        put(converted, i, word, type);
    }
    converted->length = array->length;
    converted->handle = OWNER_TAG | ++handles;
    enter(converted);
    return converted->handle;
}

const array_header *aot_plain_array_view(uint64_t handle, uint64_t type) {
    array_header *array = find(handle);
    if (array == NULL) {
        return &no_array;
    }
    if (array->length == 0) {
        array = with_type(array, (uint8_t)type);
    }
    return array->type == type ? array : &no_array;
}

const array_header *aot_plain_array_grow(uint64_t handle, uint64_t type) {
    array_header *const array = (array_header *)aot_plain_array_view(handle, type);
    if (array != &no_array) {
        reserve(array, array->length + 1);
    }
    return array;
}

uint64_t aot_plain_array_push(uint64_t handle, uint64_t word, uint64_t kind) {
    array_header *array = find(handle);
    if (array == NULL) {
        return 0;
    }
    const uint8_t type = type_of_kind(kind);
    array = with_type(array, type);
    reserve(array, array->length + 1);
    put(array, array->length, type == BOOLEAN ? word != 0 : word, type);
    ++array->length;
    return 0;
}

/* The element at `position` as `form` asks for it. */
static uint64_t load(const array_header *array, size_t position, uint64_t form) {
    const uint64_t word = word_at(array, position);
    const uint8_t type = type_at(array, position);
    if (form == FORM_INT && type != INTEGER) {
        if (type == BOOLEAN) {
            aot_report_uncaught_text("i64 requires an integer, got bool");
        }
        return integer_of(bits_double(word));
    }
    if (form == FORM_F64_BITS && type != DOUBLE) {
        if (type == BOOLEAN) {
            aot_report_uncaught_text("array element is not a number");
        }
        return double_bits((double)(int64_t)word);
    }
    return word;
}

uint64_t aot_plain_array_pop(uint64_t handle, uint64_t form) {
    array_header *const array = find(handle);
    if (array == NULL) {
        aot_report_uncaught_text("'pop' is not a method of this value");
    }
    if (array->length == 0) {
        aot_report_uncaught_text("Cannot pop from empty array");
    }
    return load(array, --array->length, form);
}

uint64_t aot_plain_index_load(uint64_t handle, int64_t index, uint64_t form) {
    const array_header *const array = find(handle);
    if (array == NULL) {
        aot_report_uncaught_text(
            "indexing supports array[number], string[number], tuple[number], object[string], instance[string]");
    }
    /* A negative index counts from the end. */
    const uint64_t position = index < 0 ? (uint64_t)index + array->length : (uint64_t)index;
    if (position >= array->length) {
        aot_report_uncaught_text("index out of bounds");
    }
    return load(array, position, form);
}

uint64_t aot_plain_index_store(uint64_t handle, int64_t index, uint64_t word, uint64_t kind) {
    array_header *array = find(handle);
    if (array == NULL) {
        aot_report_uncaught_text("unsupported index set");
    }
    if (index < 0) {
        aot_report_uncaught_text("negative index not supported");
    }
    if ((uint64_t)index >= array->length) {
        aot_report_uncaught_text("index out of bounds");
    }
    const uint8_t type = type_of_kind(kind);
    array = with_type(array, type);
    put(array, (size_t)index, type == BOOLEAN ? word != 0 : word, type);
    return 0;
}

int64_t aot_plain_array_len(uint64_t handle) {
    const array_header *const array = find(handle);
    return array != NULL ? (int64_t)array->length : 0;
}

void aot_plain_retain(uint64_t handle) {
    array_header *const array = find(handle);
    if (array != NULL) {
        ++array->owners;
    }
}

void aot_plain_release(uint64_t handle) {
    array_header *const array = find(handle);
    if (array == NULL || --array->owners != 0) {
        return;
    }
    leave(handle);
    free(array->data);
    free(array->tags);
    array->tags = NULL;
    retire(array);
}

void aot_plain_release_replaced(uint64_t old, uint64_t new) {
    if (old != new) {
        aot_plain_release(old);
    }
}

/* An error has ended the program before anything could look for it. */
int64_t aot_plain_has_exception(void) {
    return 0;
}

__attribute__((noreturn)) void aot_plain_throw_pending(void) {
    abort();
}
#else
/* An empty file is not valid C. */
typedef int adesh_native_arrays_unused;
#endif
