// cxx-check: C++ on Jarvis (LLVM's libc++, libc++abi and libunwind), for
// the boot checks. Linked statically (cxx-check-static) and dynamically
// (cxx-check, whose library throws into it). Prints "<name>: ok" when
// everything holds; any failure says which.
#include <atomic>
#include <cstdio>
#include <format>
#include <functional>
#include <iostream>
#include <map>
#include <memory>
#include <mutex>
#include <sstream>
#include <stdexcept>
#include <string>
#include <thread>
#include <typeinfo>
#include <unordered_map>
#include <vector>

#ifdef CXX_CHECK_LIBRARY
std::string checked_name(int value);
#endif

namespace {

int failures = 0;
const char* name = "cxx-check";

void check(bool holds, const std::string& what) {
    if (!holds) {
        std::cout << name << ": FAILED: " << what << '\n';
        ++failures;
    }
}

// Counts how many are alive: unwinding must destroy them.
struct Guard {
    static inline int alive = 0;
    Guard() { ++alive; }
    ~Guard() { --alive; }
};

[[noreturn]] void throw_through(int depth) {
    Guard guard;
    if (depth == 0) {
        throw std::runtime_error("deep");
    }
    throw_through(depth - 1);
}

struct Shape {
    virtual ~Shape() = default;
    virtual double area() const = 0;
};
struct Square : Shape {
    double side;
    explicit Square(double s) : side(s) {}
    double area() const override { return side * side; }
};

thread_local int per_thread = 0;

// A static object: its constructor runs before main.
struct Early {
    int value = 42;
} early;

}  // namespace

int main(int, char** argv) {
    std::string program = argv[0];
    if (program.find("static") != std::string::npos) {
        name = "cxx-check-static";
    }

    check(early.value == 42, "static constructors ran");

    // Exceptions, through frames that clean up.
    try {
        throw_through(8);
        check(false, "throw_through returned");
    } catch (const std::runtime_error& error) {
        check(std::string(error.what()) == "deep", "the exception's message");
    }
    check(Guard::alive == 0, "unwinding destroyed every guard");
    try {
        std::vector<int> small(2);
        (void)small.at(5);
        check(false, "at() past the end returned");
    } catch (const std::out_of_range&) {
    }

#ifdef CXX_CHECK_LIBRARY
    // From a shared library into the program.
    check(checked_name(3) == "value 3", "the library's result");
    try {
        checked_name(-1);
        check(false, "the library did not throw");
    } catch (const std::invalid_argument& error) {
        check(std::string(error.what()) == "negative: -1", "the library's exception");
    }
#endif

    // RTTI.
    std::unique_ptr<Shape> shape = std::make_unique<Square>(3.0);
    check(dynamic_cast<Square*>(shape.get()) != nullptr, "dynamic_cast");
    check(typeid(*shape) == typeid(Square), "typeid");
    check(shape->area() == 9.0, "virtual calls");

    // Containers, strings, formatting and streams.
    std::map<std::string, int> ordered{{"b", 2}, {"a", 1}, {"c", 3}};
    std::string keys;
    for (const auto& [key, value] : ordered) {
        keys += key;
    }
    check(keys == "abc", "std::map orders its keys");
    std::unordered_map<int, std::string> hashed;
    for (int i = 0; i < 1000; ++i) {
        hashed[i] = std::to_string(i * i);
    }
    check(hashed.at(999) == "998001", "std::unordered_map");
    check(std::format("{:>6.2f}|{:x}|{}", 3.14159, 255, "jarvis") == "  3.14|ff|jarvis",
          "std::format");
    std::ostringstream stream;
    stream << 1.5 << ' ' << 42 << ' ' << std::hex << 255;
    check(stream.str() == "1.5 42 ff", "std::ostringstream");
    std::istringstream input("17 2.5 word");
    int whole = 0;
    double fraction = 0;
    std::string word;
    input >> whole >> fraction >> word;
    check(whole == 17 && fraction == 2.5 && word == "word", "std::istringstream");
    check(std::stoi("-123") == -123 && std::stod("0.25") == 0.25, "std::stoi, std::stod");

    // Threads, a mutex, atomics and thread-locals.
    std::mutex mutex;
    std::atomic<int> sum = 0;
    std::vector<int> seen;
    std::vector<std::thread> threads;
    for (int t = 1; t <= 8; ++t) {
        threads.emplace_back([&, t] {
            per_thread = t;
            for (int i = 0; i < 1000; ++i) {
                sum.fetch_add(1, std::memory_order_relaxed);
            }
            std::lock_guard lock(mutex);
            seen.push_back(per_thread);
        });
    }
    for (auto& thread : threads) {
        thread.join();
    }
    check(sum == 8000, "atomics across threads");
    int total = 0;
    for (int value : seen) {
        total += value;
    }
    check(seen.size() == 8 && total == 36, "each thread its own thread_local");
    check(per_thread == 0, "the main thread's thread_local");

    // An exception inside a thread, caught there.
    bool caught = false;
    std::thread([&] {
        try {
            throw std::logic_error("in a thread");
        } catch (const std::logic_error&) {
            caught = true;
        }
    }).join();
    check(caught, "an exception in a thread");

    std::function<int(int)> twice = [](int x) { return x * 2; };
    check(twice(21) == 42, "std::function");

    if (failures == 0) {
        std::cout << name << ": ok" << std::endl;
    }
    return failures == 0 ? 0 : 1;
}
