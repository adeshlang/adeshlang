// Same LF-delimited input as main.adesh. Keep the file in memory during analysis.
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

int main(void) {
    FILE *file = fopen("access.tsv", "rb");
    if (!file || fseek(file, 0, SEEK_END)) return 1;
    long n = ftell(file);
    if (n < 0 || fseek(file, 0, SEEK_SET)) return 1;
    char *data = malloc((size_t)n + 1);
    if (!data || fread(data, 1, n, file) != (size_t)n) return 1;
    fclose(file);
    data[n] = 0;
    size_t success = 0, client = 0, server = 0, checkout = 0, slow = 0, invalid = 0;
    for (char *line = strtok(data, "\n"); line; line = strtok(NULL, "\n")) {
        char *code = strchr(line, '\t');
        if (!code) { invalid++; continue; }
        *code++ = 0;
        char *latency = strchr(code, '\t');
        if (!latency || strchr(latency + 1, '\t')) { invalid++; continue; }
        *latency++ = 0;
        if (!strcmp(code, "200") || !strcmp(code, "201")) success++;
        else if (!strcmp(code, "403") || !strcmp(code, "404")) client++;
        else if (!strcmp(code, "500") || !strcmp(code, "503")) {
            server++;
            checkout += !strcmp(line, "/checkout");
        } else { invalid++; continue; }
        slow += !strcmp(latency, "slow");
    }
    free(data);
    printf("success %zu\nclient_errors %zu\nserver_errors %zu\ncheckout_failures %zu\nslow %zu\ninvalid %zu\n",
           success, client, server, checkout, slow, invalid);
    return 0;
}
