// search ELF.nm COUNT TRIES SEEDS RECORD...: in which order the COUNT busiest functions have the fewest misses in the
// cache of the flash, by records of what the emulator read. Writes their names to stdout, and how good that is to
// stderr.
//
// Each seed goes its own way: it moves functions around at random, and keeps what is not worse. That is measured with
// a few parts of each record, and at the end with all of it.
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <unistd.h>

enum { SETS = 1024, LINE = 8, MAX_RECORDS = 8, MAX_COUNT = 100, MAX_SEEDS = 64 };
enum { PARTS = 8, PART = 500000, WARM_UP = 20000 };
// Those stay where they are. None fits into half of the cache anyway.
enum { MAX_SIZE = 15000 };

typedef struct {
    uint32_t start, size;
    uint64_t reads;
    char *name;
} function;

typedef struct {
    uint32_t *lines, len;
    int8_t *hot; // Which of the busiest it is in, or -1.
} record;

typedef struct {
    int order[MAX_COUNT];
    uint64_t misses;
} result;

static function *functions;
static int function_count;
static record records[MAX_RECORDS];
static int record_count;
static int busiest[MAX_COUNT], count;

static void *check(void *pointer, const char *what)
{
    if (!pointer || pointer == MAP_FAILED) {
        perror(what);
        exit(1);
    }
    return pointer;
}

static int by_start(const void *a, const void *b)
{
    const function *x = a, *y = b;
    return (x->start > y->start) - (x->start < y->start);
}

static void read_functions(const char *path)
{
    FILE *file = check(fopen(path, "r"), path);
    static char line[8000], name[8000];
    functions = check(calloc(100000, sizeof *functions), "functions");
    int n = 0;
    while (n < 100000 && fgets(line, sizeof line, file)) {
        unsigned start, size;
        char kind;
        if (sscanf(line, "%x %x %c %7999[^\n]", &start, &size, &kind, name) == 4 && strchr("tTwW", kind))
            functions[n++] = (function){start & 0x1fffffe, size, 0, strdup(name)};
    }
    fclose(file);
    qsort(functions, n, sizeof *functions, by_start);
    for (int i = 0; i < n; i++)
        if (!function_count || functions[i].start != functions[function_count - 1].start)
            functions[function_count++] = functions[i];
}

// The one in this line, or -1.
static int function_at(uint32_t line)
{
    int low = 0, high = function_count;
    while (low < high) {
        int middle = (low + high) / 2;
        if (functions[middle].start < line + LINE) low = middle + 1;
        else high = middle;
    }
    return low && line < functions[low - 1].start + functions[low - 1].size ? low - 1 : -1;
}

static void find_busiest(int wanted)
{
    for (int r = 0; r < record_count; r++)
        for (uint32_t i = 0; i < records[r].len; i++) {
            int f = function_at(records[r].lines[i]);
            if (f >= 0) functions[f].reads++;
        }
    int8_t *hot = check(malloc(function_count), "functions");
    memset(hot, -1, function_count);
    while (count < wanted) {
        int best = -1;
        for (int f = 0; f < function_count; f++)
            if (hot[f] < 0 && functions[f].size <= MAX_SIZE && functions[f].reads
                && (best < 0 || functions[f].reads > functions[best].reads))
                best = f;
        if (best < 0) break;
        hot[best] = count;
        busiest[count++] = best;
    }
    for (int r = 0; r < record_count; r++) {
        records[r].hot = check(malloc(records[r].len), "record");
        for (uint32_t i = 0; i < records[r].len; i++) {
            int f = function_at(records[r].lines[i]);
            records[r].hot[i] = f < 0 ? -1 : hot[f];
        }
    }
}

// The misses in a part of a record, but not those at its start, when the cache knows nothing yet.
static uint64_t misses_in(const record *r, uint32_t start, uint32_t end, uint32_t warm_up, const int32_t *moved)
{
    static uint32_t tags[SETS][2];
    static uint8_t oldest[SETS];
    memset(tags, 0xff, sizeof tags);
    uint64_t misses = 0;
    for (uint32_t i = start; i < end; i++) {
        int hot = r->hot[i];
        uint32_t line = (r->lines[i] + (hot < 0 ? 0 : moved[hot])) / LINE;
        uint32_t set = line % SETS, tag = line / SETS;
        if (tags[set][0] == tag) {
            oldest[set] = 1;
        } else if (tags[set][1] == tag) {
            oldest[set] = 0;
        } else {
            tags[set][oldest[set]] = tag;
            oldest[set] ^= 1;
            misses += i >= start + warm_up;
        }
    }
    return misses;
}

static uint64_t misses_of_all(const int32_t *moved)
{
    uint64_t misses = 0;
    for (int r = 0; r < record_count; r++) misses += misses_in(&records[r], 0, records[r].len, 0, moved);
    return misses;
}

// How far each function moves if they are side by side in this order, each at the start of a line.
static void place(const int *order, int32_t *moved)
{
    uint32_t at = 0x1000000; // Behind all the others. Only where they are to each other counts.
    for (int i = 0; i < count; i++) {
        const function *f = &functions[busiest[order[i]]];
        uint32_t start = f->start / LINE * LINE;
        moved[order[i]] = (int32_t)(at - start);
        at += (f->start - start + f->size + LINE - 1) / LINE * LINE;
    }
}

static uint64_t estimate(const int *order)
{
    int32_t moved[MAX_COUNT];
    place(order, moved);
    uint64_t misses = 0;
    for (int r = 0; r < record_count; r++) {
        uint32_t len = records[r].len;
        for (uint64_t part = 0; part < PARTS; part++) {
            uint32_t start = len > PART ? part * (len - PART) / PARTS : 0;
            uint32_t end = len > PART ? start + PART : len;
            misses += misses_in(&records[r], start, end, WARM_UP, moved);
        }
    }
    return misses;
}

static void search(int seed, int tries, result *result)
{
    srand(seed);
    int order[MAX_COUNT], next[MAX_COUNT];
    for (int i = 0; i < count; i++) order[i] = i;
    uint64_t best = estimate(order);
    while (tries--) {
        memcpy(next, order, sizeof next);
        int from = rand() % count, to = rand() % count, moved = next[from];
        if (rand() & 1) {
            next[from] = next[to];
        } else {
            memmove(next + from, next + from + 1, (count - 1 - from) * sizeof *next);
            memmove(next + to + 1, next + to, (count - 1 - to) * sizeof *next);
        }
        next[to] = moved;
        uint64_t misses = estimate(next);
        if (misses <= best) {
            best = misses;
            memcpy(order, next, sizeof order);
        }
    }
    int32_t moved[MAX_COUNT];
    place(order, moved);
    memcpy(result->order, order, sizeof order);
    result->misses = misses_of_all(moved);
}

int main(int argc, char **argv)
{
    if (argc < 6 || argc - 5 > MAX_RECORDS || atoi(argv[2]) > MAX_COUNT || atoi(argv[4]) > MAX_SEEDS) {
        fprintf(stderr, "Usage: %s ELF.nm COUNT TRIES SEEDS RECORD...\n", argv[0]);
        return 2;
    }
    read_functions(argv[1]);
    for (int i = 5; i < argc; i++) {
        FILE *file = check(fopen(argv[i], "rb"), argv[i]);
        fseek(file, 0, SEEK_END);
        size_t len = ftell(file) / 4;
        rewind(file);
        record *r = &records[record_count++];
        r->lines = check(malloc(len * 4 + 1), "record");
        r->len = fread(r->lines, 4, len, file);
        fclose(file);
        if (!r->len) {
            fprintf(stderr, "There is nothing in %s\n", argv[i]);
            return 1;
        }
    }
    find_busiest(atoi(argv[2]));
    int seeds = atoi(argv[4]);
    result *results = check(mmap(NULL, seeds * sizeof *results, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0),
                            "results");
    for (int seed = 0; seed < seeds; seed++) {
        results[seed].misses = UINT64_MAX;
        pid_t child = fork();
        if (child < 0) perror("fork");
        if (!child) {
            search(seed + 1, atoi(argv[3]), &results[seed]);
            _exit(0);
        }
    }
    int32_t as_they_are[MAX_COUNT] = {0};
    uint64_t now = misses_of_all(as_they_are);
    while (wait(NULL) > 0) {}
    const result *best = results;
    for (int seed = 1; seed < seeds; seed++)
        if (results[seed].misses < best->misses) best = &results[seed];
    if (best->misses == UINT64_MAX) return 1;
    int percent = (int)(100 * ((double)best->misses / now - 1));
    fprintf(stderr, "Misses in the cache: %llu as it is, and %llu in the best order (%+d%%)\n",
            (unsigned long long)now, (unsigned long long)best->misses, percent);
    // Functions that are not in this list move, too, when the firmware is built again. With 10% less, it was slower.
    if (percent > -15) {
        fprintf(stderr, "That is not worth a change\n");
        return 3;
    }
    for (int i = 0; i < count; i++) puts(functions[busiest[best->order[i]]].name);
    return 0;
}
