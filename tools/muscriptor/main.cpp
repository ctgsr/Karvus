// The MuScriptor helper: transcribe audio to notes with MuScriptor. It is linked into
// karvus, which runs it in a child process (`karvus --muscriptor-helper ARGS`, see
// src/models.rs), so a crash or a GPU driver failure can't take Karvus down; exe.cpp makes
// a standalone karvus-muscriptor from it.
//
//   karvus-muscriptor --model FILE.gguf --audio FILE.f32 [--device auto|cpu|N]
//                     [--instruments ID,ID,...] [--threads N]
//   karvus-muscriptor --devices
//
// The audio is raw 16 kHz mono float32 (little endian). Progress goes to stderr as
// "progress <phase> <fraction>" lines (phase: load, transcribe); the result goes to stdout
// as one JSON object: {"device": "...", "notes": [[onset, offset, pitch, program, drum], ...]}.
// Errors: a message on stderr and exit code 1. A closed stdin cancels.

#include "muscriptor/muscriptor.hpp"

#include <atomic>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <fstream>
#include <string>
#include <thread>
#ifdef _WIN32
#include <io.h>
#define KARVUS_READ _read
#else
#include <unistd.h>
#define KARVUS_READ ::read
#endif
#include <vector>

namespace
{
std::atomic<bool> gCancel {false};

int fail(const std::string& inMessage)
{
    std::fprintf(stderr, "error %s\n", inMessage.c_str());
    std::fflush(stderr);
    std::_Exit(1);
}

std::string jsonString(std::string_view inText)
{
    std::string out = "\"";
    for (char c: inText) {
        if (c == '"' || c == '\\') {
            out += '\\';
            out += c;
        } else if (static_cast<unsigned char>(c) < 0x20) {
            out += ' ';
        } else {
            out += c;
        }
    }
    return out + "\"";
}
} // namespace

extern "C" int karvus_muscriptor_main(int argc, char** argv)
{
    std::string model;
    std::string audio;
    std::string device = "auto";
    std::string instruments;
    int threads = 0;
    bool list = false;

    for (int i = 1; i < argc; ++i) {
        const std::string a = argv[i];
        auto next = [&]() -> std::string { return i + 1 < argc ? argv[++i] : std::string(); };
        if (a == "--model") {
            model = next();
        } else if (a == "--audio") {
            audio = next();
        } else if (a == "--device") {
            device = next();
        } else if (a == "--instruments") {
            instruments = next();
        } else if (a == "--threads") {
            threads = std::atoi(next().c_str());
        } else if (a == "--devices") {
            list = true;
        } else {
            return fail("unknown argument " + a);
        }
    }

    if (list) {
        std::string out = "{\"devices\": [";
        const auto devices = msl::availableDevices();
        for (std::size_t i = 0; i < devices.size(); ++i) {
            out += (i ? ", " : "") + jsonString(devices[i].name + " (" + devices[i].backend + ")");
        }
        out += "], \"instruments\": [";
        bool first = true;
        for (const msl::InstrumentGroup g: msl::allInstrumentGroups()) {
            out += (first ? "" : ", ") + std::string("[") + std::to_string(static_cast<int>(g)) + ", " + jsonString(msl::instrumentName(g)) + "]";
            first = false;
        }
        std::printf("%s]}\n", out.c_str());
        // karvus ends the process with _exit, which doesn't flush stdio
        std::fflush(stdout);
        return 0;
    }

    if (model.empty() || audio.empty()) {
        return fail("usage: karvus-muscriptor --model FILE.gguf --audio FILE.f32");
    }

    std::ifstream in(audio, std::ios::binary);
    if (!in) {
        return fail("cannot read " + audio);
    }
    std::vector<float> samples;
    in.seekg(0, std::ios::end);
    samples.resize(static_cast<std::size_t>(in.tellg()) / sizeof(float));
    in.seekg(0);
    in.read(reinterpret_cast<char*>(samples.data()), static_cast<std::streamsize>(samples.size() * sizeof(float)));

    // Karvus closes our stdin to cancel. (read(), not fread(): a thread blocked in fread
    // holds stdin's lock, and exit() would wait for it forever while flushing.)
    std::thread([] {
        char buf[64];
        while (KARVUS_READ(0, buf, sizeof buf) > 0) {
        }
        gCancel = true;
    }).detach();

    msl::LoadOptions load;
    if (device == "cpu") {
        load.device = msl::availableDevices().size() - 1;
    } else if (device != "auto") {
        load.device = static_cast<std::size_t>(std::atoi(device.c_str()));
    }
    load.should_cancel = [] { return gCancel.load(); };
    load.on_progress = [](float f) {
        std::fprintf(stderr, "progress load %.4f\n", f);
        std::fflush(stderr);
    };
    std::fprintf(stderr, "progress load -1\n");
    std::fflush(stderr);
    auto transcriber = msl::Transcriber::load(model, load);
    if (!transcriber) {
        return fail(msl::describe(transcriber.error()));
    }

    msl::TranscribeOptions options;
    options.n_threads = threads;
    options.should_cancel = [] { return gCancel.load(); };
    for (std::size_t p = 0; p < instruments.size();) {
        std::size_t q = instruments.find(',', p);
        if (q == std::string::npos) {
            q = instruments.size();
        }
        if (q > p) {
            options.instruments.push_back(static_cast<msl::InstrumentGroup>(std::atoi(instruments.substr(p, q - p).c_str())));
        }
        p = q + 1;
    }
    auto notes = transcriber->transcribe(samples, options, [](const msl::TranscriptionUpdate& u) {
        std::fprintf(stderr, "progress transcribe %.4f\n", u.progress);
        std::fflush(stderr);
        return !gCancel.load();
    });
    if (!notes) {
        return fail(msl::describe(notes.error()));
    }

    std::string out = "{\"device\": " + jsonString(transcriber->device().name) + ", \"notes\": [";
    char buf[128];
    for (std::size_t i = 0; i < notes->size(); ++i) {
        const msl::Note& n = (*notes)[i];
        std::snprintf(buf, sizeof buf, "%s[%.4f, %.4f, %d, %d, %s]", i ? ", " : "", n.onset, n.offset, n.pitch, n.program, n.is_drum ? "true" : "false");
        out += buf;
    }
    std::printf("%s]}\n", out.c_str());
    std::fflush(stdout);
    // no static destructors (GPU backends) while the stdin thread is still running
    std::_Exit(0);
}
