// A standalone karvus-muscriptor (karvus has the same helper built in: --muscriptor-helper).
extern "C" int karvus_muscriptor_main(int argc, char** argv);

int main(int argc, char** argv)
{
    return karvus_muscriptor_main(argc, argv);
}
