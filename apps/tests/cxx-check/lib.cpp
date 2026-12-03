// A shared library that throws: the exception crosses into the program.
#include <stdexcept>
#include <string>

std::string checked_name(int value) {
    if (value < 0) {
        throw std::invalid_argument("negative: " + std::to_string(value));
    }
    return "value " + std::to_string(value);
}
