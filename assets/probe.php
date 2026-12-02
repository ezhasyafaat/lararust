<?php

// Boots a Laravel PHP application and prints, as JSON, what lararust needs to port it.
// Usage: php probe.php <laravel-app-path>

error_reporting(E_ALL & ~E_DEPRECATED & ~E_USER_DEPRECATED);

$base = realpath($argv[1] ?? getcwd());
require $base.'/vendor/autoload.php';
$app = require $base.'/bootstrap/app.php';
$app->make(Illuminate\Contracts\Console\Kernel::class)->bootstrap();

use Illuminate\Database\Eloquent\Model;
use Illuminate\Database\Eloquent\Relations\BelongsToMany;
use Illuminate\Database\Eloquent\Relations\Relation;
use Illuminate\Foundation\Http\FormRequest;
use Illuminate\Support\Facades\Schema;

function l2r_source(ReflectionFunctionAbstract $function): ?array
{
    $file = $function->getFileName();
    if (! $file) {
        return null;
    }
    $lines = file($file);
    $start = $function->getStartLine();
    $end = $function->getEndLine();

    return ['file' => $file, 'start' => $start, 'end' => $end, 'code' => implode('', array_slice($lines, $start - 1, $end - $start + 1))];
}

function l2r_class_source(string $class): ?array
{
    $file = (new ReflectionClass($class))->getFileName();

    return $file ? ['file' => $file, 'start' => 1, 'end' => count(file($file)), 'code' => file_get_contents($file)] : null;
}

function l2r_types(?ReflectionType $type): array
{
    if ($type instanceof ReflectionNamedType) {
        return [$type->getName()];
    }
    if ($type instanceof ReflectionUnionType || $type instanceof ReflectionIntersectionType) {
        return array_merge(...array_map('l2r_types', $type->getTypes()));
    }

    return [];
}

function l2r_rules(array $rules): array
{
    $normalized = [];
    foreach ($rules as $field => $fieldRules) {
        if (is_string($fieldRules)) {
            $fieldRules = explode('|', $fieldRules);
        }
        $list = [];
        foreach ((array) $fieldRules as $rule) {
            if (is_string($rule)) {
                $list[] = $rule;
            } elseif ($rule instanceof Illuminate\Validation\Rules\Enum) {
                $type = (fn () => $this->type)->call($rule);
                $list[] = 'enum:'.$type.':'.implode(',', array_map(fn ($case) => $case->value ?? $case->name, $type::cases()));
            } elseif ($rule instanceof Illuminate\Validation\Rules\Password) {
                $list[] = 'password:'.json_encode((fn () => get_object_vars($this))->call($rule));
            } elseif (is_object($rule) && method_exists($rule, '__toString')) {
                $list[] = (string) $rule;
            } elseif (is_object($rule)) {
                $list[] = 'object:'.get_class($rule);
            } else {
                $list[] = 'unknown';
            }
        }
        $normalized[$field] = $list;
    }

    return $normalized;
}

$out = [
    'laravel_version' => $app->version(),
    'php_version' => PHP_VERSION,
    'base' => $base,
    'routes' => [],
    'models' => [],
    'form_requests' => [],
    'jobs' => [],
    'mails' => [],
    'notifications' => [],
    'events' => [],
    'listeners' => [],
    'policies' => [],
    'commands' => [],
    'other_classes' => [],
    'middleware_aliases' => app('router')->getMiddleware(),
    'middleware_groups' => app('router')->getMiddlewareGroups(),
    'schema' => [],
    'warnings' => [],
];

$formRequests = [];

foreach (app('router')->getRoutes() as $route) {
    $uses = $route->getAction()['uses'] ?? null;
    $info = [
        'methods' => $route->methods(),
        'uri' => $route->uri(),
        'name' => $route->getName(),
        'middleware' => array_values(array_filter($route->gatherMiddleware(), 'is_string')),
        'parameters' => $route->parameterNames(),
        'binding_fields' => (object) $route->bindingFields(),
        'domain' => $route->getDomain(),
        'action' => 'other',
        'controller' => null,
        'method' => null,
        'source' => null,
        'params' => [],
        'returns' => [],
        'vendor' => false,
    ];
    try {
        $reflection = null;
        if (is_string($uses) && str_contains($uses, '@')) {
            [$controller, $method] = explode('@', $uses, 2);
            $reflection = new ReflectionMethod($controller, $method);
            $info += [];
            $info['action'] = 'controller';
            $info['controller'] = $controller;
            $info['method'] = $method;
        } elseif ($uses instanceof Closure) {
            $reflection = new ReflectionFunction($uses);
            $info['action'] = 'closure';
        }
        if ($reflection) {
            $info['source'] = l2r_source($reflection);
            $info['returns'] = l2r_types($reflection->getReturnType());
            foreach ($reflection->getParameters() as $parameter) {
                $types = l2r_types($parameter->getType());
                $kind = 'other';
                foreach ($types as $type) {
                    if (class_exists($type)) {
                        if (is_subclass_of($type, FormRequest::class)) {
                            $kind = 'form_request';
                            $formRequests[$type] = true;
                        } elseif (is_subclass_of($type, Model::class)) {
                            $kind = 'model';
                        } elseif (is_a($type, Illuminate\Http\Request::class, true)) {
                            $kind = 'request';
                        } else {
                            $kind = 'service';
                        }
                    } elseif (in_array($type, ['int', 'string', 'float', 'bool'], true)) {
                        $kind = 'scalar';
                    }
                }
                $info['params'][] = ['name' => $parameter->getName(), 'types' => $types, 'kind' => $kind, 'optional' => $parameter->isOptional()];
            }
            $file = $info['source']['file'] ?? '';
            $info['vendor'] = ! str_starts_with($file, $base.'/app/') && ! str_starts_with($file, $base.'/routes/');
        } else {
            $info['vendor'] = true;
        }
    } catch (Throwable $error) {
        $out['warnings'][] = "route {$route->uri()}: {$error->getMessage()}";
    }
    $out['routes'][] = $info;
}

$classes = [];
if (is_dir($base.'/app')) {
    $files = new RecursiveIteratorIterator(new RecursiveDirectoryIterator($base.'/app', FilesystemIterator::SKIP_DOTS));
    foreach ($files as $file) {
        if ($file->getExtension() !== 'php') {
            continue;
        }
        $code = file_get_contents($file->getPathname());
        if (preg_match('/^namespace\s+([^;]+);/m', $code, $namespace)
            && preg_match('/^(?:final\s+|abstract\s+|readonly\s+)*(?:class|enum|interface|trait)\s+(\w+)/m', $code, $name)) {
            $class = $namespace[1].'\\'.$name[1];
            if (class_exists($class) || enum_exists($class)) {
                $classes[] = $class;
            }
        }
    }
}
sort($classes);

foreach ($classes as $class) {
    $reflection = new ReflectionClass($class);
    if ($reflection->isAbstract() || $reflection->isInterface()) {
        continue;
    }
    $entry = ['class' => $class, 'short' => $reflection->getShortName(), 'source' => l2r_class_source($class)];
    try {
        if ($reflection->isSubclassOf(Model::class)) {
            $model = new $class;
            $entry += [
                'table' => $model->getTable(),
                'key' => $model->getKeyName(),
                'key_type' => $model->getKeyType(),
                'incrementing' => $model->getIncrementing(),
                'timestamps' => $model->usesTimestamps(),
                'fillable' => $model->getFillable(),
                'guarded' => $model->getGuarded(),
                'hidden' => $model->getHidden(),
                'visible' => $model->getVisible(),
                'casts' => (object) $model->getCasts(),
                'appends' => (fn () => $this->appends)->call($model),
                'with' => (fn () => $this->with)->call($model),
                'route_key' => $model->getRouteKeyName(),
                'connection' => $model->getConnectionName(),
                'traits' => array_values(class_uses_recursive($class)),
                'authenticatable' => in_array(Illuminate\Contracts\Auth\Authenticatable::class, class_implements($class), true),
                'relations' => [],
            ];
            foreach ($reflection->getMethods(ReflectionMethod::IS_PUBLIC) as $method) {
                if ($method->class !== $class || $method->isStatic() || $method->getNumberOfRequiredParameters() > 0) {
                    continue;
                }
                $returns = l2r_types($method->getReturnType());
                $isRelation = false;
                foreach ($returns as $type) {
                    $isRelation = $isRelation || (class_exists($type) && is_a($type, Relation::class, true));
                }
                if (! $isRelation && $returns === []) {
                    $isRelation = (bool) preg_match('/\$this->(hasOne|hasMany|belongsTo|belongsToMany|hasOneThrough|hasManyThrough|morph\w+)\(/', l2r_source($method)['code'] ?? '');
                }
                if (! $isRelation) {
                    continue;
                }
                try {
                    $relation = $model->{$method->name}();
                    if (! $relation instanceof Relation) {
                        continue;
                    }
                    $related = $relation->getRelated();
                    $info = ['name' => $method->name, 'type' => class_basename($relation), 'related' => get_class($related), 'related_table' => $related->getTable()];
                    foreach (['foreign_key' => 'getForeignKeyName', 'owner_key' => 'getOwnerKeyName', 'local_key' => 'getLocalKeyName'] as $key => $getter) {
                        if (method_exists($relation, $getter)) {
                            $info[$key] = $relation->{$getter}();
                        }
                    }
                    if ($relation instanceof BelongsToMany) {
                        $info['pivot_table'] = $relation->getTable();
                        $info['foreign_pivot_key'] = $relation->getForeignPivotKeyName();
                        $info['related_pivot_key'] = $relation->getRelatedPivotKeyName();
                    }
                    $entry['relations'][] = $info;
                } catch (Throwable $error) {
                    $out['warnings'][] = "relation {$class}::{$method->name}: {$error->getMessage()}";
                }
            }
            $out['models'][] = $entry;
        } elseif ($reflection->isSubclassOf(FormRequest::class)) {
            $formRequests[$class] = true;
        } elseif ($reflection->isSubclassOf(Illuminate\Mail\Mailable::class)) {
            $out['mails'][] = $entry;
        } elseif ($reflection->isSubclassOf(Illuminate\Notifications\Notification::class)) {
            $out['notifications'][] = $entry;
        } elseif ($reflection->isSubclassOf(Illuminate\Console\Command::class)) {
            $entry['signature'] = (fn () => $this->signature ?? null)->call($reflection->newInstanceWithoutConstructor());
            $out['commands'][] = $entry;
        } elseif ($reflection->implementsInterface(Illuminate\Contracts\Queue\ShouldQueue::class) && ! str_contains($class, '\\Listeners\\')) {
            $out['jobs'][] = $entry;
        } elseif (str_contains($class, '\\Events\\')) {
            $out['events'][] = $entry;
        } elseif (str_contains($class, '\\Listeners\\')) {
            $out['listeners'][] = $entry;
        } elseif (str_contains($class, '\\Policies\\')) {
            $out['policies'][] = $entry;
        } elseif (! str_contains($class, '\\Http\\Controllers\\') && ! str_contains($class, '\\Providers\\')) {
            $out['other_classes'][] = $entry;
        }
    } catch (Throwable $error) {
        $out['warnings'][] = "class {$class}: {$error->getMessage()}";
    }
}

foreach (array_keys($formRequests) as $class) {
    $entry = ['class' => $class, 'short' => class_basename($class), 'rules' => (object) [], 'authorize' => null, 'messages' => (object) [], 'source' => l2r_class_source($class)];
    try {
        $request = $class::create('/', 'POST');
        $request->setContainer($app)->setRedirector($app->make(Illuminate\Routing\Redirector::class));
        if (method_exists($request, 'rules')) {
            $entry['rules'] = (object) l2r_rules($app->call([$request, 'rules']));
        }
        if (method_exists($request, 'authorize')) {
            $entry['authorize'] = l2r_source(new ReflectionMethod($request, 'authorize'))['code'] ?? null;
        }
        if (method_exists($request, 'messages')) {
            $entry['messages'] = (object) $request->messages();
        }
    } catch (Throwable $error) {
        $out['warnings'][] = "form request {$class}: {$error->getMessage()}";
    }
    $out['form_requests'][] = $entry;
}

try {
    foreach (Schema::getTables() as $table) {
        $out['schema'][] = [
            'name' => $table['name'],
            'columns' => Schema::getColumns($table['name']),
            'indexes' => array_values(Schema::getIndexes($table['name'])),
            'foreign_keys' => array_values(Schema::getForeignKeys($table['name'])),
        ];
    }
} catch (Throwable $error) {
    $out['warnings'][] = "schema: {$error->getMessage()}";
}

echo json_encode($out, JSON_PRETTY_PRINT | JSON_UNESCAPED_SLASHES | JSON_INVALID_UTF8_SUBSTITUTE), "\n";
