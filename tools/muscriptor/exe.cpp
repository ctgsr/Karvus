// A standalone karvus-muscriptor (karvus has the same helpers built in: --muscriptor-helper,
// --separate-helper). With "separate" as its first argument it splits audio into stems.
#include <cstring>

extern "C" int karvus_muscriptor_main(int argc, char** argv);
extern "C" int karvus_separate_main(int argc, char** argv);

int main(int argc, char** argv)
{
    if (argc > 1 && std::strcmp(argv[1], "separate") == 0) {
        return karvus_separate_main(argc - 1, argv + 1);
    }
    return karvus_muscriptor_main(argc, argv);
}
