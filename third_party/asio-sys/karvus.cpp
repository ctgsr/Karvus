// KARVUS: the SDK's functions with C names, so one set of bindings fits every compiler.
#include <windows.h>
#include <cstdint> // (asio.h includes it too: not inside extern "C")
#include "asiosys.h"
extern "C" {
#include "asio.h"
}
#include "sdk/common/asio.cpp"
#include "asiodrivers.h"

bool loadAsioDriver(char *name);

extern "C" {
ASIOError get_sample_rate(double *rate) { return ASIOGetSampleRate(reinterpret_cast<ASIOSampleRate *>(rate)); }
ASIOError set_sample_rate(double rate) { return ASIOSetSampleRate(rate); }
ASIOError can_sample_rate(double rate) { return ASIOCanSampleRate(rate); }
bool load_asio_driver(char *name) { return loadAsioDriver(name); }
void remove_current_driver() {
	if (asioDrivers)
		asioDrivers->removeCurrentDriver();
}
int32_t get_driver_names(char **names, int32_t max) {
	AsioDrivers ad;
	return ad.getDriverNames(names, max);
}
}
