<?php

declare(strict_types=1);

// Runtime check of code generated from tests/fixtures/petstore.yaml. Usage: php check.php <generated-dir>

use Acme\PetClient\Client;
use Acme\PetClient\Exception\ApiException;
use Acme\PetClient\Exception\UnexpectedStatusCodeException;
use Acme\PetClient\Exception\ValidationException;
use Acme\PetClient\Model\AdoptAnimalFilter;
use Acme\PetClient\Model\AdoptAnimalRequest;
use Acme\PetClient\Model\AdoptAnimalRequestMeta;
use Acme\PetClient\Model\Cat;
use Acme\PetClient\Model\Dog;
use Acme\PetClient\Model\Error;
use Acme\PetClient\Model\LoginRequest;
use Acme\PetClient\Model\NewPet;
use Acme\PetClient\Model\NewPetOwner;
use Acme\PetClient\Model\Pet;
use Acme\PetClient\Enum\PetStatus;
use Nyholm\Psr7\Factory\Psr17Factory;
use Nyholm\Psr7\Response;
use Psr\Http\Client\ClientInterface;
use Psr\Http\Message\RequestInterface;
use Psr\Http\Message\ResponseInterface;
use Symfony\Component\Validator\Validation;

require __DIR__ . '/vendor/autoload.php';

$dir = $argv[1] ?? throw new InvalidArgumentException('Usage: php check.php <generated-dir>');
spl_autoload_register(static function (string $class) use ($dir): void {
    $prefix = 'Acme\\PetClient\\';
    if (str_starts_with($class, $prefix)) {
        require $dir . '/' . str_replace('\\', '/', substr($class, strlen($prefix))) . '.php';
    }
});

function check(bool $condition, string $message): void
{
    if (!$condition) {
        fwrite(STDERR, "FAIL: $message\n");
        exit(1);
    }
}

function throws(callable $fn, string $class): Throwable
{
    try {
        $fn();
    } catch (Throwable $e) {
        check($e instanceof $class, "expected $class, got " . $e::class . ': ' . $e->getMessage());

        return $e;
    }
    check(false, "expected $class, nothing thrown");
}

final class FakeHttp implements ClientInterface
{
    public ?RequestInterface $request = null;

    public function __construct(private ResponseInterface $response) {}

    public function sendRequest(RequestInterface $request): ResponseInterface
    {
        $this->request = $request;

        return $this->response;
    }
}

$petJson = [
    'id' => 7,
    'name' => 'Rex',
    'vaccinated' => false,
    'tags' => null,
    'status' => 'in-stock',
    'createdAt' => '2026-01-02T03:04:05.123Z',
    'owner' => ['email' => 'a@example.com', 'phone' => null],
    'attributes' => ['legs' => 4],
    'friends' => [['id' => 8, 'name' => 'Bo', 'vaccinated' => true, 'tags' => ['x'], 'status' => 'sold', 'createdAt' => '2026-01-01T00:00:00+00:00']],
];

// Models: decoding, false/null handling (jane patch cases), round trip.
$pet = Pet::fromArray($petJson);
check(false === $pet->vaccinated, 'required bool false survives');
check(null === $pet->tags, 'required nullable array accepts null');
check(PetStatus::InStock === $pet->status, 'enum decoded');
check('2026-01-02T03:04:05+00:00' === $pet->createdAt->format(DATE_ATOM), 'fractional date-time parsed');
check($pet->friends[0] instanceof Pet, 'list of models decoded');
$out = $pet->toArray();
check(array_key_exists('tags', $out) && null === $out['tags'], 'required nullable array is sent as null');
check(!array_key_exists('chipId', $out), 'optional null is skipped');
check('in-stock' === $out['status'] && 4 === $out['attributes']['legs'], 'enum/map encoded');
check(['email' => 'a@example.com'] === $out['owner'], 'nested optional null skipped');
throws(static fn () => Pet::fromArray(['name' => 'x']), UnexpectedValueException::class);
check('{}' === json_encode(Pet::fromArray(['attributes' => []] + $petJson)->toArray()['attributes']), 'empty map encodes as {}');
check(12 === Pet::fromArray(['code' => 12] + $petJson)->code && 'x' === Pet::fromArray(['code' => 'x'] + $petJson)->code, 'scalar union');
check(null === Pet::fromArray(['birthDate' => ''] + $petJson)->birthDate, 'empty optional date is null, not now');
throws(static fn () => Pet::fromArray(['createdAt' => ''] + $petJson), UnexpectedValueException::class);

// Validation via Symfony attributes.
$validator = Validation::createValidatorBuilder()->enableAttributeMapping()->getValidator();
check(0 === count($validator->validate($pet)), 'valid pet has no violations: ' . $validator->validate($pet));
$bad = new NewPet(name: '', vaccinated: true, tags: ['far-too-long-tag'], chipId: 'AB/12x', owner: new NewPetOwner(email: 'nope'));
$paths = array_map(static fn ($v) => $v->getPropertyPath(), iterator_to_array($validator->validate($bad)));
sort($paths);
check(['chipId', 'name', 'owner.email', 'tags[0]'] === $paths, 'violations: ' . implode(',', $paths));
check(0 === count($validator->validate(new NewPet(name: 'ok', vaccinated: true, tags: null, chipId: 'AB/123456'))), 'pattern with slash matches');
check(1 === count($validator->validate(new NewPet(name: 'ok', vaccinated: true, tags: null, weight: 0.7))), 'float enum checked');
check(0 === count($validator->validate(new NewPet(name: 'ok', vaccinated: true, tags: null, weight: 1.5))), 'float enum value accepted');

// Client.
$factory = new Psr17Factory();
$json = static fn (int $status, mixed $body): Response => new Response($status, ['Content-Type' => 'application/json'], json_encode($body));
$client = static fn (FakeHttp $http): Client => new Client($http, $factory, $factory, validator: $validator);

$http = new FakeHttp($json(200, [$petJson]));
$pets = $client($http)->listPets(10, PetStatus::Sold, ['a', 'b c'], 'req-1');
check($pets[0] instanceof Pet, 'list response decoded');
check('https://api.example.com/v1/pets?status=sold&tags=a&tags=b%20c&limit=10' === (string) $http->request->getUri(), 'uri: ' . $http->request->getUri());
check('req-1' === $http->request->getHeaderLine('X-Request-Id'), 'header sent');

$http = new FakeHttp($json(201, $petJson));
$client($http)->createPet(new NewPet(name: 'Rex', vaccinated: true, tags: null));
check('{"name":"Rex","vaccinated":true,"tags":null}' === (string) $http->request->getBody(), 'body: ' . $http->request->getBody());
check('POST' === $http->request->getMethod() && 'application/json' === $http->request->getHeaderLine('Content-Type'), 'method/content type');
throws(static fn () => $client(new FakeHttp($json(201, $petJson)))->createPet(new NewPet(name: '', vaccinated: true, tags: null)), ValidationException::class);

$e = throws(static fn () => $client(new FakeHttp($json(404, ['code' => 404, 'message' => 'gone'])))->getPet(5), ApiException::class);
check($e->body instanceof Error && 'gone' === $e->body->message && 404 === $e->getCode(), 'documented error body decoded');
throws(static fn () => $client(new FakeHttp(new Response(503)))->getPet(5), ApiException::class);
throws(static fn () => $client(new FakeHttp(new Response(418)))->getPet(5), UnexpectedStatusCodeException::class);

$http = new FakeHttp(new Response(204));
$client($http)->deletePet(5);
check('https://api.example.com/v1/pets/5' === (string) $http->request->getUri(), 'path param');
$client($http)->uploadPhoto('a/b', 'PNG');
check(str_ends_with((string) $http->request->getUri(), '/pets/a%2Fb/photo') && 'PNG' === (string) $http->request->getBody(), 'raw body + encoded path');

// Discriminated union, external $ref, cookies, deepObject query, multipart body.
$http = new FakeHttp($json(200, ['petType' => 'Dog', 'bark' => true, 'owner' => ['name' => 'Ann']]));
$dog = $client($http)->adoptAnimal(
    session: 'a b',
    body: new AdoptAnimalRequest(name: 'Bo', photo: $factory->createStream('PNG'), tags: ['x', 'y'], meta: new AdoptAnimalRequestMeta(source: 'web')),
    filter: new AdoptAnimalFilter(species: 'dog', minAge: 2),
);
check($dog instanceof Dog && 'Ann' === $dog->owner?->name, 'implicit discriminator value + external model');
check('session=a%20b' === $http->request->getHeaderLine('Cookie'), 'cookie: ' . $http->request->getHeaderLine('Cookie'));
check('https://api.example.com/v1/animals?filter%5Bspecies%5D=dog&filter%5BminAge%5D=2' === (string) $http->request->getUri(), 'deepObject: ' . $http->request->getUri());
check(1 === preg_match('/^multipart\/form-data; boundary=(\w+)$/', $http->request->getHeaderLine('Content-Type'), $m), 'multipart content type');
$b = $m[1];
$expected = "--$b\r\nContent-Disposition: form-data; name=\"name\"\r\n\r\nBo\r\n"
    . "--$b\r\nContent-Disposition: form-data; name=\"photo\"; filename=\"photo\"\r\nContent-Type: application/octet-stream\r\n\r\nPNG\r\n"
    . "--$b\r\nContent-Disposition: form-data; name=\"tags\"\r\n\r\nx\r\n"
    . "--$b\r\nContent-Disposition: form-data; name=\"tags\"\r\n\r\ny\r\n"
    . "--$b\r\nContent-Disposition: form-data; name=\"meta\"\r\nContent-Type: application/json\r\n\r\n{\"source\":\"web\"}\r\n"
    . "--$b--\r\n";
check($expected === (string) $http->request->getBody(), 'multipart body: ' . $http->request->getBody());
$cat = $client(new FakeHttp($json(200, ['petType' => 'cat', 'name' => 'Tom'])))->adoptAnimal(session: 's', body: new AdoptAnimalRequest(name: 'Tom', photo: 'raw'));
check($cat instanceof Cat && 'Tom' === $cat->name, 'mapped discriminator value');
throws(static fn () => $client(new FakeHttp($json(200, ['petType' => 'fish'])))->adoptAnimal(session: 's', body: new AdoptAnimalRequest(name: 'x', photo: 'y')), UnexpectedValueException::class);

// Form body.
$http = new FakeHttp(new Response(204));
$client($http)->login(new LoginRequest(username: 'a b', password: 'p&q', remember: true));
check('username=a%20b&password=p%26q&remember=true' === (string) $http->request->getBody(), 'form body: ' . $http->request->getBody());
check('application/x-www-form-urlencoded' === $http->request->getHeaderLine('Content-Type'), 'form content type');

echo "OK\n";
