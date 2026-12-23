// KARVUS: what src/bindings/asio_bindings.rs was made from (see README-KARVUS.md)
#include "asiosys.h"
extern "C" {
#include "asio.h"
ASIOError get_sample_rate(double *rate);
ASIOError set_sample_rate(double rate);
ASIOError can_sample_rate(double rate);
bool load_asio_driver(char *name);
void remove_current_driver();
int32_t get_driver_names(char **names, int32_t max);
}
