// Stem separation: splits a mix into stems with a BS-RoFormer / Mel-Band RoFormer model on
// ggml. Like the MuScriptor helper it runs in a child process of karvus
// (`karvus --separate-helper ARGS`, see src/models.rs and src/separate.rs).
//
//   --model FILE.gguf --audio FILE.f32 --out PREFIX [--device auto|cpu|N] [--overlap N]
//   [--threads N]
//
// The audio is raw 44.1 kHz interleaved stereo float32 (little endian). Progress goes to
// stderr as "progress <phase> <fraction>" lines (phase: load, separate, write); stem N is
// written to PREFIX.N.f32 in the same format, and one JSON object goes to stdout:
// {"device": "...", "stems": N}. Errors: "error ..." on stderr and exit code 1. A closed
// stdin cancels.

#include "bs_roformer/inference.h"
#include "muscriptor/muscriptor.hpp"

#include <ggml-backend.h>
#include <ggml-cpu.h>

#include <algorithm>
#include <atomic>
#include <cstdio>
#include <cstdlib>
#include <fstream>
#include <string>
#include <thread>
#include <vector>
#ifdef _WIN32
#include <io.h>
#define KARVUS_READ _read
#else
#include <unistd.h>
#define KARVUS_READ ::read
#endif

namespace msl
{
// muscriptor.cpp's choice of devices (its src/device_backend.hpp)
struct InitialisedBackend {
    ggml_backend_t backend = nullptr;
    Device device;
};
using SupportCheck = std::function<std::string(ggml_backend_dev_t)>;
InitialisedBackend initBackend(std::optional<std::size_t> inDevice, const SupportCheck& inCheck);
} // namespace msl

namespace
{
std::atomic<bool> gCancel {false};

int fail(const std::string& inMessage)
{
    std::fprintf(stderr, "error %s\n", inMessage.c_str());
    std::fflush(stderr);
    std::_Exit(1);
}

void progress(const char* inPhase, float inFraction)
{
    std::fprintf(stderr, "progress %s %.4f\n", inPhase, inFraction);
    std::fflush(stderr);
}
} // namespace

extern "C" int karvus_separate_main(int argc, char** argv)
{
    std::string model, audio, out, device = "auto";
    int threads = 0, overlap = 0;
    for (int i = 1; i < argc; ++i) {
        const std::string a = argv[i];
        auto next = [&]() -> std::string { return i + 1 < argc ? argv[++i] : std::string(); };
        if (a == "--model") {
            model = next();
        } else if (a == "--audio") {
            audio = next();
        } else if (a == "--out") {
            out = next();
        } else if (a == "--device") {
            device = next();
        } else if (a == "--overlap") {
            overlap = std::atoi(next().c_str());
        } else if (a == "--threads") {
            threads = std::atoi(next().c_str());
        } else {
            return fail("unknown argument " + a);
        }
    }
    if (model.empty() || audio.empty() || out.empty()) {
        return fail("usage: --model FILE.gguf --audio FILE.f32 --out PREFIX");
    }
    std::vector<float> samples;
    {
        std::ifstream in(audio, std::ios::binary);
        if (!in) {
            return fail("cannot read " + audio);
        }
        in.seekg(0, std::ios::end);
        samples.resize(static_cast<std::size_t>(in.tellg()) / (2 * sizeof(float)) * 2);
        in.seekg(0);
        in.read(reinterpret_cast<char*>(samples.data()), static_cast<std::streamsize>(samples.size() * sizeof(float)));
    }
    if (samples.empty()) {
        return fail("there is no audio");
    }
    // Karvus closes our stdin to cancel (read(), not fread(): see main.cpp)
    std::thread([] {
        char buf[64];
        while (KARVUS_READ(0, buf, sizeof buf) > 0) {
        }
        gCancel = true;
    }).detach();

    try {
        progress("load", 0.0f);
        std::optional<std::size_t> which;
        if (device == "cpu") {
            which = msl::availableDevices().size() - 1;
        } else if (device != "auto") {
            which = static_cast<std::size_t>(std::atoi(device.c_str()));
        }
        // every op of these models runs on each backend ggml has
        const msl::InitialisedBackend b = msl::initBackend(which, [](ggml_backend_dev_t) { return std::string(); });
        if (ggml_backend_is_cpu(b.backend)) {
            ggml_backend_cpu_set_n_threads(b.backend, threads > 0 ? threads : static_cast<int>(std::max(1u, std::thread::hardware_concurrency()) + 1) / 2);
        }
        Inference engine(model, b.backend);
        progress("load", 1.0f);
        if (engine.GetSampleRate() != 44100) {
            return fail("the model needs another sample rate");
        }
        const int n = overlap > 0 ? overlap : engine.GetDefaultNumOverlap();
        auto stems = engine.Process(
            samples, engine.GetDefaultChunkSize(), n, [](float f) { progress("separate", f); }, [] { return gCancel.load(); });
        std::vector<float>().swap(samples);
        for (std::size_t s = 0; s < stems.size(); ++s) {
            progress("write", static_cast<float>(s) / static_cast<float>(stems.size()));
            std::ofstream f(out + "." + std::to_string(s) + ".f32", std::ios::binary);
            f.write(reinterpret_cast<const char*>(stems[s].data()), static_cast<std::streamsize>(stems[s].size() * sizeof(float)));
            f.close();
            if (!f) {
                return fail("cannot write the stems (is the disk full?)");
            }
            std::vector<float>().swap(stems[s]);
        }
        std::string name;
        for (char c: b.device.name) {
            name += (c == '"' || c == '\\' || static_cast<unsigned char>(c) < 0x20) ? ' ' : c;
        }
        std::printf("{\"device\": \"%s\", \"stems\": %zu}\n", name.c_str(), stems.size());
        std::fflush(stdout);
    } catch (const std::exception& e) {
        return fail(gCancel ? "cancelled" : e.what());
    }
    // no static destructors (GPU backends) while the stdin thread is still running
    std::_Exit(0);
}
